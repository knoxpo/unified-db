use crate::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use unicode_segmentation::UnicodeSegmentation;
#[cfg(test)]
mod audit_tests;
mod cache;
#[cfg(test)]
mod cold_tests;
mod dependencies;
#[cfg(test)]
mod group_commit_tests;
#[cfg(test)]
mod insert_constraint_tests;
mod management;
mod migrations;
mod namespaces;
mod object_storage;
#[cfg(test)]
mod object_storage_tests;
#[cfg(test)]
mod range_conflict_tests;
#[cfg(test)]
mod range_tests;
#[cfg(test)]
mod receipt_tests;
mod related;
#[cfg(test)]
mod related_tests;
mod roles;
#[cfg(test)]
mod scale_invariant_tests;
mod search;
#[cfg(test)]
mod search_tests;
mod shared_state;
mod system_catalog;
#[cfg(test)]
mod transaction_state_tests;
use crate::audit::AuditLog;
use management::decode_scope;
pub use search::{
    FacetBucket, FacetResult, FieldStats, SearchFacet, SearchFilter, SearchHighlight,
    SearchRequest, SearchResponse, SearchResponseHit, SearchSnippet, SearchSort, SearchSuggestion,
    search_analyzers,
};
use shared_state::{
    Access, AccessMap, ENTRY_PREFIX, Identity, ReceiptLookup, Receipts, RecentWrites, Records,
    Shared, TextStats, held_estimate,
};

#[derive(Clone)]
pub struct Session {
    pub(crate) principal: String,
    pub(crate) tenant: String,
    pub(crate) admin: bool,
    database: [u8; 16],
    revalidate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("principal", &self.principal)
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}
impl Session {
    pub fn principal(&self) -> &str {
        &self.principal
    }
    pub fn tenant(&self) -> &str {
        &self.tenant
    }
    /// Trusted, bounded authentication callback; it must never perform I/O or call database APIs.
    pub fn with_revalidator(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.revalidate = Some(Arc::new(check));
        self
    }
    fn valid(&self) -> bool {
        self.revalidate.as_ref().is_none_or(|check| check())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionToken {
    incarnation: [u8; 16],
    sequence: u64,
    revision: [u8; 16],
}
#[derive(Debug, Clone)]
pub struct VersionedRow {
    pub row: LabeledRow,
    pub version: VersionToken,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitReceipt {
    pub incarnation: [u8; 16],
    pub sequence: u64,
    pub request_id: String,
    pub digest: [u8; 32],
    pub durable: bool,
    pub expires_unix: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub principal: String,
    pub tenant: String,
    pub operation: String,
    pub sequence: u64,
    pub success: bool,
    pub timestamp_unix: u64,
    /// Fixed adapter metadata such as a coalesced failure count; never client payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Derived {
    ordered: Vec<String>,
    terms: BTreeMap<String, BTreeMap<String, Vec<usize>>>,
    lengths: BTreeMap<String, usize>,
    adjacency: Vec<String>,
    /// For a table with a search index: one facet code per column, in column order
    /// (`facet_code`), so facet counts read no row. Not saved: computed by `derive` and again
    /// when postings are rebuilt at open, the only records counting reads.
    #[serde(skip)]
    codes: Vec<u128>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRow {
    table: String,
    tenant: String,
    key: Key,
    row: Shared<Row>,
    version: u64,
    revision: [u8; 16],
    derived: Derived,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_unix_ms: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    sequence: u64,
    /// Older snapshots have no text entries in `access`; never treat that absence as an
    /// empty posting. They retain the exact canonical-record fallback without a migration.
    #[serde(default)]
    text_postings: bool,
    catalog_epoch: u64,
    security_epoch: u64,
    next_id: u64,
    #[serde(default = "shared_state::default_namespaces")]
    namespaces: Shared<BTreeSet<String>>,
    tables: Shared<BTreeMap<String, Table>>,
    records: Records,
    table_versions: imbl::OrdMap<String, u64>,
    grants: Shared<BTreeMap<String, BTreeMap<String, AccessPolicy>>>,
    #[serde(default)]
    roles: Shared<BTreeMap<String, Role>>,
    #[serde(default)]
    memberships: Shared<BTreeMap<String, BTreeSet<String>>>,
    #[serde(default)]
    routine_sources: Shared<BTreeMap<String, String>>,
    #[serde(default)]
    routine_source_stale: Shared<BTreeSet<String>>,
    routines: Shared<BTreeMap<String, Routine>>,
    triggers: Shared<Vec<Trigger>>,
    #[serde(deserialize_with = "shared_state::deserialize_schemas")]
    schemas: Shared<BTreeMap<String, BTreeMap<u64, serde_json::Value>>>,
    named_types: Shared<BTreeMap<String, DataType>>,
    #[serde(default)]
    storage_connections: Shared<BTreeMap<String, StorageConnection>>,
    #[serde(default)]
    object_namespace: Option<[u8; 16]>,
    receipts: Receipts,
    /// Events read from a format that kept audit inside the state; moved into the audit log
    /// at open and never written back.
    #[serde(default, rename = "audit", skip_serializing)]
    legacy_audit: Vec<AuditEvent>,
    #[serde(default)]
    audit_policy: AuditPolicy,
    /// Encrypts the audit log. Kept in the state so that rotating the database key, which
    /// re-encrypts the state, never leaves the audit log unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audit_key: Option<[u8; 32]>,
    #[serde(skip)]
    access: Access,
    /// Document counts and summed field lengths for search, maintained with `access`.
    #[serde(skip)]
    text_stats: TextStats,
    /// Running totals over `records`, maintained with `access`.
    #[serde(skip)]
    totals: Totals,
    /// Records written by recent commits, for checking range reads at commit.
    #[serde(skip)]
    recent_writes: RecentWrites,
}

/// Totals a commit would otherwise recompute by walking every record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Totals {
    /// Admission estimate of `impacts`: each (posting, record) pair at `held_estimate`, and
    /// each record they hold once. Not saved; rebuilt with `impacts`.
    #[serde(skip)]
    impact_bytes: usize,
    /// Optional acceleration only: mandatory text entries remain in `access` on disk.
    #[serde(skip, default = "default_impact_limit")]
    impact_limit: usize,
    #[serde(skip)]
    impacts_disabled: bool,
    /// `(deadline, record key)` of every record that carries an expiry.
    expiring: imbl::OrdSet<(u64, Identity)>,
    /// Record count per table and tenant, for choosing between a scan and lookups.
    rows: imbl::OrdMap<Identity, imbl::OrdMap<Identity, u64>>,
    /// Beside every text posting: how often the word occurs in each record's field and how
    /// long that field is, with the record itself. A match is scored, and its columns read,
    /// from here without looking its record up.
    /// Not saved: each holds its record, so it is rebuilt at open from the tables that have
    /// search indexes.
    #[serde(skip)]
    impacts: imbl::OrdMap<Identity, imbl::OrdMap<Identity, Impact>>,
}

fn impact_limit(limits: &Limits) -> usize {
    let budget = limits.budget();
    // Leave room for two checkpoint layers and bound the decoded-row accelerator by the
    // device budget too. Exhaustion sheds acceleration, never mandatory index entries.
    budget
        .admission
        .saturating_sub(budget.layer.saturating_mul(2))
        .min(limits.memory() / 4)
}
fn default_impact_limit() -> usize {
    impact_limit(&Limits::default())
}
impl Default for Totals {
    fn default() -> Self {
        Self {
            impact_bytes: 0,
            impact_limit: default_impact_limit(),
            impacts_disabled: false,
            expiring: Default::default(),
            rows: Default::default(),
            impacts: Default::default(),
        }
    }
}

/// What one text posting says about one record.
#[derive(Debug, Clone)]
struct Impact {
    /// Occurrences and field length, packed by `impact`.
    packed: u64,
    /// Exact positions for fields of at most 128 tokens. Longer fields must use the
    /// canonical matcher; a truncated mask is never accepted as their complete positions.
    positions: u128,
    /// The record as stored when the posting was written; every write of a record
    /// rewrites its postings, so this is always the current one.
    record: Arc<StoredRow>,
}
impl PartialEq for Impact {
    fn eq(&self, other: &Self) -> bool {
        self.packed == other.packed
            && self.positions == other.positions
            && Arc::ptr_eq(&self.record, &other.record)
    }
}

/// FNV-1a: a fast hash for short keys that only this process sees.
#[derive(Default, Clone, Copy)]
pub(super) struct Fnv(u64);
impl std::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut hash = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = hash;
    }
}
pub(super) type FastSet<K> = std::collections::HashSet<K, std::hash::BuildHasherDefault<Fnv>>;
pub(super) type FastMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<Fnv>>;

/// One record's share of the score for one query term, and the record it belongs to.
type Share = (Identity, f64, Arc<StoredRow>);

/// A match kept for a search page. Ordered so that the greatest is the worst kept: the
/// lowest score, and among equal scores the one that arrived last.
struct Kept {
    score: f64,
    arrival: usize,
    stored: Arc<StoredRow>,
}
impl Ord for Kept {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.arrival.cmp(&other.arrival))
    }
}
impl PartialOrd for Kept {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Kept {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Kept {}

/// Occurrences in the high half, field length in words in the low half.
fn impact(occurrences: usize, length: usize) -> u64 {
    let half = |n: usize| n.min(u32::MAX as usize) as u64;
    half(occurrences) << 32 | half(length)
}
/// The text postings of one record with their `impact`, under the same entry names
/// `visit_access_keys` gives them.
fn visit_impacts(t: &Table, r: &StoredRow, mut visit: impl FnMut(String, u64, u128)) {
    if r.derived.terms.is_empty() {
        return;
    }
    let prefix = access_prefix(t, &r.tenant, "text");
    for (scope, terms) in &r.derived.terms {
        let length = r.derived.lengths.get(scope).copied().unwrap_or(0);
        for (term, positions) in terms {
            visit(
                format!("{prefix}{scope}:{term}"),
                impact(positions.len(), length),
                positions
                    .iter()
                    .filter(|p| **p < 128)
                    .fold(0, |mask, p| mask | (1u128 << p)),
            );
        }
    }
}
impl Totals {
    fn shed_impacts(&mut self) {
        self.impacts = Default::default();
        self.impact_bytes = 0;
        self.impacts_disabled = true;
    }
    fn add_impacts(&mut self, table: &Table, row: &Arc<StoredRow>, key: &Identity) {
        if self.impacts_disabled || row.derived.terms.is_empty() {
            return;
        }
        let mut held = 0usize;
        visit_impacts(table, row, |entry, packed, positions| {
            let size = impact_entry_bytes(&entry, key);
            if self
                .impacts
                .entry(entry.into())
                .or_default()
                .insert(
                    key.clone(),
                    Impact {
                        packed,
                        positions,
                        record: row.clone(),
                    },
                )
                .is_none()
            {
                held = held.saturating_add(size);
            }
        });
        if held > 0 {
            self.impact_bytes = self
                .impact_bytes
                .saturating_add(held)
                .saturating_add(crate::model::estimate_row(&row.row));
        }
        if self.impact_bytes > self.impact_limit {
            self.shed_impacts();
        }
    }
    fn count(&mut self, row: &StoredRow, added: bool) {
        // Looked up by borrowed names: this runs for every written row and must not allocate
        // once the table and tenant are known.
        let (table, tenant) = (row.table.as_str(), row.tenant.as_str());
        if added {
            match self.rows.get_mut(table) {
                Some(tenants) => match tenants.get_mut(tenant) {
                    Some(rows) => *rows += 1,
                    None => {
                        tenants.insert(tenant.into(), 1);
                    }
                },
                None => {
                    self.rows
                        .insert(table.into(), imbl::OrdMap::unit(tenant.into(), 1));
                }
            }
            return;
        }
        let Some(tenants) = self.rows.get_mut(table) else {
            return;
        };
        if tenants.get_mut(tenant).is_some_and(|rows| {
            *rows = rows.saturating_sub(1);
            *rows == 0
        }) {
            tenants.remove(tenant);
        }
        if tenants.is_empty() {
            self.rows.remove(table);
        }
    }
}
fn resident_estimate(row: &StoredRow) -> usize {
    crate::model::estimate_row(&row.row).saturating_add(1024)
}
/// Admission estimate of `impacts`: what `replace_record` adds up as postings come and go.
fn impact_bytes(impacts: &imbl::OrdMap<Identity, imbl::OrdMap<Identity, Impact>>) -> usize {
    let mut rows = BTreeMap::new();
    let mut bytes = 0usize;
    for (entry, held) in impacts {
        for (key, impact) in held {
            bytes = bytes.saturating_add(impact_entry_bytes(entry, key));
            rows.entry(key).or_insert(&impact.record);
        }
    }
    rows.values().fold(bytes, |sum, row| {
        sum.saturating_add(crate::model::estimate_row(&row.row))
    })
}

fn impact_entry_bytes(entry: &str, key: &str) -> usize {
    held_estimate(entry, key).saturating_add(std::mem::size_of::<u128>())
}

/// What admission counts against `Budget::admission`: the memory layer of records
/// (memory-only tables and changes not yet in a run) and the derived entries held in memory
/// for every record: index entries, search postings, expiry deadlines and text statistics.
/// Records in runs on disk cost nothing else.
/// ponytail: deadlines and text statistics pay a flat `PER_ENTRY` each (both set lengths
/// are O(1)); a long key or term costs more than that, exact counters are the upgrade.
/// Receipts and the recent-writes window are bounded by retention and their own budget.
fn memory_bytes(s: &State) -> usize {
    const PER_ENTRY: usize = 128;
    s.records
        .hot_bytes()
        .saturating_add(s.access.bytes())
        .saturating_add(s.totals.impact_bytes)
        .saturating_add(
            s.totals
                .expiring
                .len()
                .saturating_add(s.text_stats.len())
                .saturating_mul(PER_ENTRY),
        )
}
fn build_totals(s: &State) -> Result<Totals> {
    let mut totals = Totals {
        impact_limit: s.totals.impact_limit,
        ..Totals::default()
    };
    for entry in s.records.iter() {
        let (key, row) = entry?;
        totals.count(&row, true);
        if let Some(deadline) = row.expires_unix_ms {
            totals.expiring.insert((deadline, key.clone()));
        }
        if let Some(table) = s.tables.get(&row.table)
            && !totals.impacts_disabled
        {
            let row = coded(table, row);
            totals.add_impacts(table, &row, &key);
        }
    }
    totals.impact_bytes = impact_bytes(&totals.impacts);
    Ok(totals)
}

/// Read statements and savepoints pin one immutable root; mutation owns a detached state.
#[derive(Clone)]
struct WorkingState(Arc<State>);
impl std::ops::Deref for WorkingState {
    type Target = State;
    fn deref(&self) -> &State {
        &self.0
    }
}
impl std::ops::DerefMut for WorkingState {
    fn deref_mut(&mut self) -> &mut State {
        // State detachment shares collection roots; updates copy only affected tree paths.
        Arc::make_mut(&mut self.0)
    }
}
impl Default for State {
    fn default() -> Self {
        Self {
            sequence: 0,
            text_postings: true,
            catalog_epoch: 0,
            security_epoch: 0,
            next_id: 0,
            namespaces: default_namespaces().into(),
            tables: Default::default(),
            records: Default::default(),
            table_versions: Default::default(),
            grants: Default::default(),
            roles: Default::default(),
            memberships: Default::default(),
            routine_sources: Default::default(),
            routine_source_stale: Default::default(),
            routines: Default::default(),
            triggers: Default::default(),
            schemas: Default::default(),
            named_types: Default::default(),
            storage_connections: Default::default(),
            object_namespace: None,
            receipts: Default::default(),
            legacy_audit: Vec::new(),
            audit_policy: AuditPolicy::default(),
            audit_key: None,
            access: Default::default(),
            text_stats: Default::default(),
            totals: Default::default(),
            recent_writes: Default::default(),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistentBatch {
    version: u16,
    sequence: u64,
    tables: Option<BTreeMap<String, Table>>,
    #[serde(default)]
    namespaces: Option<BTreeSet<String>>,
    #[serde(
        default,
        deserialize_with = "crate::json::deserialize_optional_schema_registry"
    )]
    schemas: Option<BTreeMap<String, BTreeMap<u64, serde_json::Value>>>,
    named_types: Option<BTreeMap<String, DataType>>,
    #[serde(default)]
    storage_connections: Option<BTreeMap<String, StorageConnection>>,
    #[serde(default)]
    object_namespace: Option<[u8; 16]>,
    grants: Option<BTreeMap<String, BTreeMap<String, AccessPolicy>>>,
    #[serde(default)]
    roles: Option<BTreeMap<String, Role>>,
    #[serde(default)]
    memberships: Option<BTreeMap<String, BTreeSet<String>>>,
    #[serde(default)]
    routine_sources: Option<BTreeMap<String, String>>,
    #[serde(default)]
    routine_source_stale: Option<BTreeSet<String>>,
    routines: Option<BTreeMap<String, Routine>>,
    triggers: Option<Vec<Trigger>>,
    catalog_epoch: u64,
    security_epoch: u64,
    next_id: u64,
    writes: Vec<(Identity, Option<Arc<StoredRow>>)>,
    receipt_scope: String,
    receipt: CommitReceipt,
    /// Only in batches written before audit had its own log.
    #[serde(default, skip_serializing)]
    audit: Vec<AuditEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audit_policy: Option<AuditPolicy>,
}
struct Inner {
    snapshots: Vec<std::sync::Weak<State>>,
    state: Arc<State>,
    store: Option<storage::Store>,
    audit: AuditLog,
    stopped: bool,
    /// A batch is being synced without the lock. `state` is the last durable one meanwhile,
    /// and the log must not be touched: take the lock through `Database::settled`.
    syncing: bool,
    durable_since_checkpoint: usize,
    /// Log bytes appended since the last checkpoint.
    wal_since_checkpoint: usize,
    /// Growth of the memory layer (`memory_layer`) from durable commits since the last
    /// checkpoint. Memory-only rows, which never leave it, do not count.
    layer_since_checkpoint: usize,
    next_expiry: Option<u64>,
    /// Unix second of the next receipt retention pass; lookups check expiry themselves.
    receipt_prune_at: u64,
    /// The run checkpoint being written in the background, if any.
    checkpoint: Option<CheckpointJob>,
    /// The merge of older runs being written in the background, if any.
    merge: Option<MergeJob>,
}

/// A run checkpoint written without the commit lock. The log was sealed when it began, so
/// commits go on into a new one; the commit leader installs its files once they are written.
struct CheckpointJob {
    rotation: storage::Rotation,
    /// The state it writes out. What changed since stays in memory over the new run.
    from: Arc<State>,
    work: std::thread::JoinHandle<Result<(storage::Written, usize)>>,
}

/// Closing waits for a checkpoint being written; its files are removed at the next open.
/// ponytail: no cancellation, so closing during a large merge waits for it.
impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(job) = self.checkpoint.take() {
            let _ = job.work.join();
        }
        if let Some(job) = self.merge.take() {
            let _ = job.work.join();
        }
    }
}

/// Writes `from`'s run checkpoint through `rotation`; runs on the checkpoint's own thread.
fn write_background(
    from: &State,
    rotation: &storage::Rotation,
    horizon: u64,
    mergeable: usize,
) -> Result<(storage::Written, usize)> {
    let mut written = None;
    let replaced = checkpoint_files(from, false, horizon, mergeable, &mut |run, write| {
        written = Some(match run {
            None => rotation.write_snapshot(write)?,
            Some((entries, _)) => rotation.write(entries, write)?,
        });
        Ok(())
    })?;
    Ok((written.ok_or(Error::StorageUnavailable)?, replaced))
}

/// Installs the background checkpoint once its files are written, or, with `wait`, after
/// waiting for them. The records it wrote out then leave memory; what changed since stays.
/// A failure stops writes: every record is still in the logs, and the next open replays them.
fn finish_checkpoint(inner: &mut Inner, wait: bool) -> Result<()> {
    if inner
        .checkpoint
        .as_ref()
        .is_none_or(|job| !wait && !job.work.is_finished())
    {
        return Ok(());
    }
    let job = inner.checkpoint.take().ok_or(Error::StorageUnavailable)?;
    let written = job
        .work
        .join()
        .map_err(|_| Error::StorageUnavailable)
        .and_then(|written| written);
    if inner.stopped {
        return Ok(());
    }
    let installed = written.and_then(|(written, replaced)| {
        let store = inner.store.as_mut().ok_or(Error::StorageUnavailable)?;
        if !store.install_rotation(&job.rotation, written, replaced)? {
            return Ok(None);
        }
        Ok(Some(store.open_runs()?))
    });
    match installed {
        Ok(Some(runs)) => {
            inner.state = Arc::new(rebased_state(&inner.state, &job.from, runs));
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => {
            inner.stopped = true;
            Err(error)
        }
    }
}
#[derive(Clone)]
pub struct Database {
    inner: Arc<Mutex<Inner>>,
    incarnation: [u8; 16],
    limits: Limits,
    read_only: bool,
    object_storage: Option<Arc<dyn ObjectStorage>>,
    file_gate: Arc<Mutex<()>>,
    /// Commits waiting for the commit lock. Whoever holds it runs them all.
    commits: Arc<Mutex<VecDeque<Pending>>>,
    /// Signalled when a batch sync taken outside the lock has finished.
    synced: Arc<std::sync::Condvar>,
    /// Tests hold this to gather several commits into one batch.
    #[cfg(test)]
    commit_gate: Arc<std::sync::RwLock<()>>,
    /// Tests hold this to keep a batch sync in flight.
    #[cfg(test)]
    sync_gate: Arc<std::sync::RwLock<()>>,
    /// Tests hold this to keep a background checkpoint being written.
    #[cfg(test)]
    checkpoint_gate: Arc<std::sync::RwLock<()>>,
    /// Tests hold this to keep a background merge being written.
    #[cfg(test)]
    merge_gate: Arc<std::sync::RwLock<()>>,
}

type CommitRun = Box<dyn FnOnce(&mut Inner) -> Result<CommitReceipt> + Send>;

/// A commit ready to run under the commit lock, and where its outcome goes.
struct Pending {
    run: CommitRun,
    reply: std::sync::mpsc::SyncSender<Result<CommitReceipt>>,
}

/// What a commit changes in `Inner`. A batch's result is held here while its sync runs.
type Published = (Arc<State>, Option<u64>, u64, usize, usize, usize);

fn published(inner: &Inner) -> Published {
    (
        inner.state.clone(),
        inner.next_expiry,
        inner.receipt_prune_at,
        inner.durable_since_checkpoint,
        inner.wal_since_checkpoint,
        inner.layer_since_checkpoint,
    )
}

fn publish(inner: &mut Inner, to: Published) {
    (
        inner.state,
        inner.next_expiry,
        inner.receipt_prune_at,
        inner.durable_since_checkpoint,
        inner.wal_since_checkpoint,
        inner.layer_since_checkpoint,
    ) = to;
}

/// Runs every waiting commit under the commit lock, then makes the batch durable with a single
/// sync taken without the lock, so the commits that arrive meanwhile form the next batch.
///
/// While that sync runs readers keep the last durable state: nothing of the batch is visible,
/// and no commit is reported successful, before the sync returns. Every other user of the log
/// waits for it (`Database::settled`). If it fails the outcome of the whole batch is unknown:
/// writes stop and the published state does not move.
fn lead<'a>(
    database: &'a Database,
    mut inner: std::sync::MutexGuard<'a, Inner>,
) -> Result<std::sync::MutexGuard<'a, Inner>> {
    // A finished background checkpoint is installed before the batch, so a batch that fails
    // goes back to a state the store's generation agrees with. Commits wait for one still
    // being written once the new log or memory layer has grown to the trigger size, so at
    // most two memory layers of that size exist: a load is held to the pace of writing out
    // its own changes. Merges of older runs have their own thread (`MergeJob`).
    let layer = database.limits.budget().layer;
    let behind = inner.wal_since_checkpoint >= layer || inner.layer_since_checkpoint >= layer;
    // A failure stops writes; the batch's commits then fail.
    let _ = finish_checkpoint(&mut inner, behind);
    // A merge is never waited for here: it changes only which runs hold the records.
    // A checkpoint that could not keep the run count within its bound waits for the merge;
    // with `MERGE_RUNS` well below it, that takes a merge slower than several checkpoints.
    let crowd = crowded(&inner);
    let _ = finish_merge(&mut inner, crowd);
    start_merge(database, &mut inner);
    let waiting = std::mem::take(
        &mut *database
            .commits
            .lock()
            .map_err(|_| Error::StorageUnavailable)?,
    );
    let before = published(&inner);
    // A batch is refused, rather than of unknown outcome, only if nothing of it became
    // durable on the way: a checkpoint inside the batch, or a payload that pushed the batch
    // past one record, syncs the commits before it.
    let progress_before = (
        inner.store.as_ref().map(storage::Store::durable_progress),
        inner.audit.durable_progress(),
    );
    let outcomes: Vec<_> = waiting
        .into_iter()
        .map(|pending| ((pending.run)(&mut inner), pending.reply))
        .collect();
    // With nothing left unsynced the batch is already durable, even if the store has since
    // failed at a checkpoint. Otherwise only a sync that returns settles it.
    let log_unsynced = inner
        .store
        .as_ref()
        .is_some_and(|store| store.has_unsynced());
    let audit_unsynced = inner.audit.has_unsynced();
    let mut refused = false;
    let durable = if log_unsynced || audit_unsynced {
        let batch = published(&inner);
        publish(&mut inner, before);
        // The batch's audit events are synced with its log records: an acknowledged commit
        // always has them, and a failure of either leaves the whole batch unknown.
        // Beginning a sync writes the batch's records. A refusal before any byte of the batch
        // reached a file (a full device while extending the log) is a plain failure of the
        // whole batch; anything else leaves it unknown.
        let files = (|| -> Result<Vec<storage::FileBox>> {
            let mut files = Vec::new();
            if log_unsynced {
                let store = inner.store.as_mut().ok_or(Error::StorageUnavailable)?;
                match store.begin_sync() {
                    Ok(file) => files.push(file),
                    Err(error) => {
                        refused = !store.is_poisoned()
                            && Some(store.durable_progress()) == progress_before.0;
                        return Err(error.into());
                    }
                }
            }
            match inner.audit.begin_sync() {
                Ok(file) => files.extend(file),
                Err(error) => {
                    refused = !log_unsynced
                        && !inner.audit.is_poisoned()
                        && inner.audit.durable_progress() == progress_before.1
                        && inner.store.as_ref().map(storage::Store::durable_progress)
                            == progress_before.0;
                    return Err(error);
                }
            }
            Ok(files)
        })();
        let durable = match files {
            Ok(files) => {
                inner.syncing = true;
                drop(inner);
                #[cfg(test)]
                drop(database.sync_gate.read());
                let synced = files.iter().all(|file| file.sync_data().is_ok());
                inner = database
                    .inner
                    .lock()
                    .map_err(|_| Error::StorageUnavailable)?;
                inner.syncing = false;
                database.synced.notify_all();
                let log = !log_unsynced
                    || inner
                        .store
                        .as_mut()
                        .is_some_and(|store| store.finish_sync(synced).is_ok());
                let audit = !audit_unsynced || inner.audit.finish_sync(synced).is_ok();
                log && audit
            }
            Err(_) => false,
        };
        if durable {
            publish(&mut inner, batch);
            if inner.audit.compact_if_due(&database.limits, now()).is_err() {
                // The batch is durable; only writes after it stop.
                inner.stopped = true;
            }
        } else if refused {
            // Nothing of the batch was written: its events go with it, and writes go on.
            inner.audit.discard_pending();
        } else {
            inner.stopped = true;
        }
        durable
    } else {
        true
    };
    for (outcome, reply) in outcomes {
        let _ = reply.send(match outcome {
            Ok(_) if refused => Err(Error::StorageUnavailable),
            Ok(_) if !durable => Err(Error::CommitUnknown),
            settled => settled,
        });
    }
    Ok(inner)
}

/// Operating-system entropy, drawn 64 identifiers at a time: one system call per written
/// row was a measurable share of an insert. Handed-out bytes are erased from the pool.
fn random_id() -> Result<[u8; 16]> {
    const POOL: usize = 1024;
    thread_local! {
        static ENTROPY: std::cell::RefCell<([u8; POOL], usize)> =
            const { std::cell::RefCell::new(([0; POOL], POOL)) };
    }
    ENTROPY.with(|pool| {
        let (bytes, used) = &mut *pool.borrow_mut();
        if *used == POOL {
            getrandom::getrandom(bytes).map_err(|_| Error::StorageUnavailable)?;
            *used = 0;
        }
        let mut id = [0; 16];
        id.copy_from_slice(&bytes[*used..*used + 16]);
        bytes[*used..*used + 16].fill(0);
        *used += 16;
        Ok(id)
    })
}
fn encode<T: Serialize>(v: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(v).map_err(|_| Error::Validation("encoding".into()))
}

// Count first so a large checkpoint never doubles a nearly full plaintext Vec.
#[cfg(test)]
fn encode_snapshot<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    encode_snapshot_bounded(value, storage::MAX_SNAPSHOT_BYTES)
}

fn encode_snapshot_bounded<T: Serialize>(value: &T, limit: u64) -> Result<Vec<u8>> {
    use std::io::{self, Write};
    struct Counter {
        length: u64,
        limit: u64,
        exceeded: bool,
    }
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let Some(length) = self
                .length
                .checked_add(bytes.len() as u64)
                .filter(|n| *n <= self.limit)
            else {
                self.exceeded = true;
                return Err(io::Error::other("snapshot size limit"));
            };
            self.length = length;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter {
        length: 0,
        limit,
        exceeded: false,
    };
    if serde_json::to_writer(&mut counter, value).is_err() {
        return Err(if counter.exceeded {
            Error::ResourceLimit("snapshot bytes".into())
        } else {
            Error::Validation("snapshot encoding".into())
        });
    }
    let length = usize::try_from(counter.length)
        .map_err(|_| Error::ResourceLimit("snapshot address space".into()))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| Error::ResourceLimit("snapshot allocation".into()))?;
    struct ExactBuffer {
        bytes: Vec<u8>,
        length: usize,
    }
    impl Write for ExactBuffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self
                .bytes
                .len()
                .checked_add(bytes.len())
                .is_none_or(|n| n > self.length)
            {
                return Err(io::Error::other("snapshot changed during encoding"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = ExactBuffer { bytes, length };
    serde_json::to_writer(&mut buffer, value)
        .map_err(|_| Error::Validation("snapshot encoding changed".into()))?;
    if buffer.bytes.len() != length {
        return Err(Error::Validation("snapshot encoding changed".into()));
    }
    Ok(buffer.bytes)
}
/// Derived entries saved with a run checkpoint, so open need not read every record to rebuild
/// them. They describe the durable records only. Index entries are in the runs; earlier
/// checkpoints saved them here, and open still reads those.
#[derive(Serialize, Deserialize)]
struct Derivations {
    #[serde(default, skip_serializing)]
    access: Option<AccessMap>,
    text_stats: TextStats,
    totals: Totals,
}

/// A run checkpoint's snapshot: the state without its records, and the derived entries.
fn run_snapshot<'a>(state: &'a State, derived: &'a Derivations) -> impl Serialize + 'a {
    #[derive(Serialize)]
    struct Snapshot<'a> {
        version: u16,
        state: &'a State,
        derived: &'a Derivations,
    }
    Snapshot {
        version: object_storage::format_version(state),
        state,
        derived,
    }
}

fn state_snapshot(state: &State) -> impl Serialize + '_ {
    #[derive(Serialize)]
    struct Snapshot<'a> {
        version: u16,
        state: &'a State,
    }
    Snapshot {
        version: object_storage::format_version(state),
        state,
    }
}

struct RestoredSnapshot {
    version: u16,
    state: State,
    derived: Option<Derivations>,
}
impl<'de> Deserialize<'de> for RestoredSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{
            Error, MapAccess, Visitor,
            value::{MapAccessDeserializer, StringDeserializer},
        };
        struct Replay<A> {
            first: Option<String>,
            inner: A,
        }
        impl<'de, A: MapAccess<'de>> MapAccess<'de> for Replay<A> {
            type Error = A::Error;
            fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
                &mut self,
                seed: K,
            ) -> std::result::Result<Option<K::Value>, A::Error> {
                if let Some(key) = self.first.take() {
                    seed.deserialize(StringDeserializer::<A::Error>::new(key))
                        .map(Some)
                } else {
                    self.inner.next_key_seed(seed)
                }
            }
            fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
                &mut self,
                seed: V,
            ) -> std::result::Result<V::Value, A::Error> {
                self.inner.next_value_seed(seed)
            }
        }
        struct SnapshotVisitor;
        impl<'de> Visitor<'de> for SnapshotVisitor {
            type Value = RestoredSnapshot;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a versioned or legacy snapshot")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let first = map
                    .next_key::<String>()?
                    .ok_or_else(|| A::Error::custom("empty snapshot"))?;
                if !matches!(first.as_str(), "version" | "state") {
                    return Ok(RestoredSnapshot {
                        version: 1,
                        derived: None,
                        state: State::deserialize(MapAccessDeserializer::new(Replay {
                            first: Some(first),
                            inner: map,
                        }))?,
                    });
                }
                let mut version = None;
                let mut state = None;
                let mut derived = None;
                let mut key = Some(first);
                while let Some(field) = key {
                    match field.as_str() {
                        "version" if version.is_none() => version = Some(map.next_value::<u16>()?),
                        "state" if state.is_none() => state = Some(map.next_value::<State>()?),
                        "derived" if derived.is_none() => {
                            derived = Some(map.next_value::<Derivations>()?)
                        }
                        "version" | "state" | "derived" => {
                            return Err(A::Error::custom("duplicate snapshot field"));
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                    key = map.next_key()?;
                }
                let version = version
                    .filter(|v| matches!(v, 2..=4))
                    .ok_or_else(|| A::Error::custom("unsupported snapshot version"))?;
                Ok(RestoredSnapshot {
                    version,
                    state: state.ok_or_else(|| A::Error::missing_field("state"))?,
                    derived,
                })
            }
        }
        decoder.deserialize_map(SnapshotVisitor)
    }
}
fn scope(principal: &str, tenant: &str) -> String {
    format!("{}:{principal}{tenant}", principal.len())
}
fn receipt_key(s: &Session, id: &str) -> Identity {
    format!(
        "{}:{}:{}:{}:{}:{}",
        s.principal.len(),
        s.principal,
        s.tenant.len(),
        s.tenant,
        id.len(),
        id
    )
    .into()
}
fn record_key(table: &Table, tenant: &str, key: &Key) -> Result<Identity> {
    // The table id in sixteen hex digits, a colon, then the hex of the tenant and the key
    // values encoded as one key. Built in place: this runs for every row read or written.
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let tenant = Value::Text(tenant.into());
    let bytes = crate::model::encode_values(std::iter::once(&tenant).chain(key))?;
    let mut identity = String::with_capacity(17 + bytes.len() * 2);
    for shift in (0..16).rev() {
        identity.push(DIGITS[((table.id >> (shift * 4)) & 15) as usize] as char);
    }
    identity.push(':');
    for byte in bytes {
        identity.push(DIGITS[(byte >> 4) as usize] as char);
        identity.push(DIGITS[(byte & 15) as usize] as char);
    }
    Ok(identity.into())
}

/// Every tenant's records of one table: record keys start with the table's fixed-width id.
fn table_rows<'a>(
    records: &'a Records,
    table: &Table,
) -> impl Iterator<Item = Result<Arc<StoredRow>>> + 'a {
    let prefix = format!("{:016x}:", table.id);
    records
        .range(Identity::from(prefix.as_str())..Identity::from(format!("{prefix}g")))
        .map(|entry| entry.map(|(_, row)| row))
}

fn materialized_row_bytes(row: &Row) -> usize {
    // Row maps reserve spare nodes/slots; payload-only accounting misses most scalar storage.
    let slots = row.len().saturating_mul(3).max(11);
    crate::model::estimate_row(row)
        .saturating_add(std::mem::size_of::<LabeledRow>() + 128)
        .saturating_add(
            slots.saturating_mul(
                std::mem::size_of::<(String, Datum)>() + std::mem::size_of::<usize>(),
            ),
        )
}
fn hex(bytes: &[u8]) -> String {
    const D: &[u8] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(D[(b >> 4) as usize] as char);
        s.push(D[(b & 15) as usize] as char);
    }
    s
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
// Checkpoints start once the log since the last one, or the growth of the memory layer, reaches
// `Budget::layer` (the memtable share of `Limits::memory_bytes`). A log byte of an indexed row
// costs about twice that in memory, so the log alone let each layer reach about 120 MB of
// estimate at a 32 MiB layer.

/// What a checkpoint frees from memory: the changes since the last one and their index
/// entries, as admission estimates them.
fn memory_layer(s: &State) -> usize {
    s.records.hot_bytes().saturating_add(s.access.bytes())
}

impl Database {
    pub fn inherit_object_storage(mut self, source: &Database) -> Self {
        self.object_storage = source.object_storage.clone();
        self
    }
    pub fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
    pub fn memory() -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner {
                snapshots: Vec::new(),
                state: Arc::new(State::default()),
                store: None,
                audit: AuditLog::memory(),
                stopped: false,
                syncing: false,
                durable_since_checkpoint: 0,
                wal_since_checkpoint: 0,
                layer_since_checkpoint: 0,
                next_expiry: None,
                receipt_prune_at: 0,
                checkpoint: None,
                merge: None,
            })),
            incarnation: random_id()?,
            limits: Limits::default(),
            read_only: false,
            object_storage: None,
            file_gate: Arc::new(Mutex::new(())),
            commits: Arc::default(),
            synced: Arc::default(),
            #[cfg(test)]
            commit_gate: Arc::default(),
            #[cfg(test)]
            sync_gate: Arc::default(),
            #[cfg(test)]
            checkpoint_gate: Arc::default(),
            #[cfg(test)]
            merge_gate: Arc::default(),
        })
    }
    pub fn open(path: impl AsRef<Path>, key: [u8; 32]) -> Result<Self> {
        Self::open_in(storage::real(), path, key)
    }
    /// Applies memory limits before decoding recovery data or rebuilding acceleration.
    pub fn open_with_limits(path: impl AsRef<Path>, key: [u8; 32], limits: Limits) -> Result<Self> {
        Self::open_configured(storage::real(), path, key, limits)
    }
    /// Opens the database on `filesystem`: the operating system's, or a simulated disk in tests.
    pub fn open_in(
        filesystem: Arc<dyn storage::FileSystem>,
        path: impl AsRef<Path>,
        key: [u8; 32],
    ) -> Result<Self> {
        Self::open_configured(filesystem, path, key, Limits::default())
    }
    fn open_configured(
        filesystem: Arc<dyn storage::FileSystem>,
        path: impl AsRef<Path>,
        key: [u8; 32],
        limits: Limits,
    ) -> Result<Self> {
        storage::runs::set_cache_budgets(&limits.budget());
        let path = path.as_ref();
        let (mut store, recovery) =
            storage::Store::open_with_checkpoint_in(filesystem.clone(), path, key, |reader, _| {
                serde_json::from_reader::<_, RestoredSnapshot>(std::io::BufReader::with_capacity(
                    64 * 1024,
                    reader,
                ))
                .map_err(|_| storage::StorageError::Corruption("snapshot decoding".into()))
            })?;
        // Preserve the exact old format before this binary can publish upgraded metadata.
        // Verify the encrypted backup by opening and comparing its authenticated recovery image.
        let legacy_checkpoint = recovery
            .checkpoint
            .as_ref()
            .is_some_and(|snapshot| snapshot.version < 3);
        let upgraded = recovery.batches.iter().any(|bytes| {
            serde_json::from_slice::<serde_json::Value>(bytes)
                .ok()
                .is_some_and(|v| matches!(v.get("version").and_then(|v| v.as_u64()), Some(3 | 4)))
        });
        if !upgraded && (legacy_checkpoint || !recovery.batches.is_empty()) {
            let id = hex(&random_id()?);
            let destination = path.with_file_name(format!(
                "{}.pre-studio-v3-{id}",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("database")
            ));
            store.backup(&destination)?;
            let (verification, recovered) = storage::Store::open_with_checkpoint_in(
                filesystem.clone(),
                &destination,
                key,
                |reader, _| {
                    std::io::copy(reader, &mut std::io::sink())
                        .map(|_| ())
                        .map_err(|e| storage::StorageError::Unavailable(e.to_string()))
                },
            )?;
            if recovered.metadata != recovery.metadata || recovered.batches != recovery.batches {
                return Err(Error::Corruption);
            }
            drop(verification);
        }
        let (mut state, derived) = match recovery.checkpoint {
            Some(snapshot) => (snapshot.state, snapshot.derived),
            None => (State::default(), None),
        };
        // The run holds the records written out at the last run checkpoint; the snapshot's
        // records and the log replayed next are the changes since, layered over it.
        let runs = store.open_runs()?;
        state.receipts.set_cold(&runs);
        state.access.set_cold(&runs);
        // A run checkpoint saved the derived entries of its records, in the runs or (before
        // entries moved there) in the snapshot. Replaying the log through the mutation funnel
        // keeps them current, so no record is read to rebuild them; a schema change in the
        // log (rare) falls back to rebuilding from every record.
        let mut maintained = derived.is_some();
        if let Some(derived) = derived {
            if let Some(legacy) = derived.access {
                state.access = Access::from_legacy(legacy, &runs);
            }
            state.text_stats = derived.text_stats;
            state.totals = derived.totals;
        }
        state.totals.impact_limit = impact_limit(&limits);
        state.records.set_cold(runs);
        for bytes in recovery.batches {
            let batch: PersistentBatch =
                serde_json::from_slice(&bytes).map_err(|_| Error::Corruption)?;
            if ![1, 2, 3, 4].contains(&batch.version) {
                return Err(Error::Corruption);
            }
            if batch.tables.is_some() || batch.schemas.is_some() || batch.named_types.is_some() {
                maintained = false;
            }
            if batch.sequence > state.sequence {
                apply_batch(&mut state, batch, maintained)?;
            }
        }
        // No memory-only row may have been persisted. Run records are durable by construction
        // (a run checkpoint writes only durable tables), so the changes since are what to check.
        for (_, r) in state.records.changed() {
            if state
                .tables
                .get(&r.table)
                .is_none_or(|t| t.storage != StoragePolicy::Durable)
            {
                return Err(Error::Corruption);
            }
        }
        if maintained {
            let rebuilt = build_impacts(&state)?;
            state.totals.impacts = rebuilt.impacts;
            state.totals.impact_bytes = rebuilt.impact_bytes;
            state.totals.impacts_disabled = rebuilt.impacts_disabled;
        } else {
            state.access = build_access(&state)?;
            state.text_stats = build_text_stats(&state)?;
            state.totals = build_totals(&state)?;
        }
        let audit = open_audit(&filesystem, path, &mut store, &mut state)?;
        let db = Self {
            inner: Arc::new(Mutex::new(Inner {
                snapshots: Vec::new(),
                state: Arc::new(state),
                store: Some(store),
                audit,
                stopped: false,
                syncing: false,
                durable_since_checkpoint: 0,
                wal_since_checkpoint: 0,
                layer_since_checkpoint: 0,
                next_expiry: None,
                receipt_prune_at: 0,
                checkpoint: None,
                merge: None,
            })),
            incarnation: random_id()?,
            limits,
            read_only: false,
            object_storage: None,
            file_gate: Arc::new(Mutex::new(())),
            commits: Arc::default(),
            synced: Arc::default(),
            #[cfg(test)]
            commit_gate: Arc::default(),
            #[cfg(test)]
            sync_gate: Arc::default(),
            #[cfg(test)]
            checkpoint_gate: Arc::default(),
            #[cfg(test)]
            merge_gate: Arc::default(),
        };
        db.check_changes()?;
        Ok(db)
    }
    pub fn with_limits(mut self, limits: Limits) -> Self {
        storage::runs::set_cache_budgets(&limits.budget());
        if let Ok(mut inner) = self.inner.lock() {
            let totals = &mut Arc::make_mut(&mut inner.state).totals;
            totals.impact_limit = impact_limit(&limits);
            if totals.impact_bytes > totals.impact_limit {
                totals.shed_impacts();
            }
        }
        self.limits = limits;
        self
    }
    /// Trusted embedding bootstrap, never constructed from an unauthenticated request.
    pub fn admin_session(&self, tenant: impl Into<String>) -> Session {
        Session {
            principal: "bootstrap".into(),
            tenant: tenant.into(),
            admin: true,
            database: self.incarnation,
            revalidate: None,
        }
    }
    pub fn administrative_session(
        &self,
        principal: impl Into<String>,
        tenant: impl Into<String>,
    ) -> Session {
        Session {
            principal: principal.into(),
            tenant: tenant.into(),
            admin: true,
            database: self.incarnation,
            revalidate: None,
        }
    }
    /// Identity must already have been authenticated by the trusted host adapter.
    pub fn session(&self, principal: impl Into<String>, tenant: impl Into<String>) -> Session {
        Session {
            principal: principal.into(),
            tenant: tenant.into(),
            admin: false,
            database: self.incarnation,
            revalidate: None,
        }
    }
    /// The commit lock once no batch sync is in flight: for anything that touches the log or
    /// replaces the state outside a commit.
    fn settled(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        let mut inner = self.inner.lock().map_err(|_| Error::StorageUnavailable)?;
        while inner.syncing {
            inner = self
                .synced
                .wait(inner)
                .map_err(|_| Error::StorageUnavailable)?;
        }
        Ok(inner)
    }

    /// `settled`, with no background checkpoint left in flight: for what replaces the
    /// generation (a checkpoint, a backup, a key rotation) or arms a storage fault.
    fn quiesced(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        let mut inner = self.settled()?;
        finish_checkpoint(&mut inner, true)?;
        finish_merge(&mut inner, true)?;
        Ok(inner)
    }

    pub fn begin(&self, session: &Session) -> Result<Transaction> {
        if session.database != self.incarnation || !session.valid() {
            return Err(Error::Denied);
        }
        let mut inner = self.inner.lock().map_err(|_| Error::StorageUnavailable)?;
        if inner.stopped {
            return Err(Error::StorageUnavailable);
        }
        // Expiry replaces the state, which a batch being synced is about to do as well: it
        // waits for the next call, a few milliseconds later.
        if !inner.syncing {
            cache::purge_expired(&mut inner, cache::now_ms()?)?;
        }
        inner.snapshots.retain(|s| s.strong_count() != 0);
        let snapshot = Arc::downgrade(&inner.state);
        if !inner
            .snapshots
            .iter()
            .any(|existing| existing.ptr_eq(&snapshot))
        {
            inner.snapshots.push(snapshot);
        }
        Ok(Transaction {
            database: self.clone(),
            namespace: public_namespace(),
            session: session.clone(),
            snapshot: inner.state.clone(),
            working: WorkingState(inner.state.clone()),
            read_tables: BTreeSet::new(),
            read_records: BTreeSet::new(),
            read_ranges: Vec::new(),
            read_record_bytes: 0,
            writes: imbl::OrdSet::new(),
            write_tables: BTreeSet::new(),
            mode: None,
            metadata: false,
            security: false,
            routine_metadata: false,
            failed: false,
            savepoints: vec![],
            control: Provenance::Durable,
            depth: 0,
            deferred_constraints: false,
            started: Instant::now(),
            statement_started: Instant::now(),
            work: 0,
            clocks_read_at: 0,
            bytes: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
            active_triggers: vec![],
            call_depth: 0,
            evaluation_depth: 0,
            clock: None,
            regexes: BTreeMap::new(),
            routine_steps: 0,
            request_digest: None,
            audit_operation: None,
            audit_success: true,
            pending_files: BTreeMap::new(),
            search_memo: None,
            policy_memo: None,
        })
    }
    pub fn lookup_receipt(&self, session: &Session, id: &str) -> Result<Option<CommitReceipt>> {
        if session.database != self.incarnation || !session.valid() {
            return Err(Error::Denied);
        }
        let inner = self.inner.lock().map_err(|_| Error::StorageUnavailable)?;
        let key = receipt_key(session, id);
        match inner.state.receipts.lookup(&key, now())? {
            ReceiptLookup::New => Ok(None),
            ReceiptLookup::Live(r) => Ok(Some(r.as_ref().clone())),
            ReceiptLookup::Expired => Err(Error::ReceiptExpired),
        }
    }
    pub fn checkpoint(&self, session: &Session) -> Result<()> {
        self.require_writable()?;
        self.admin(session)?;
        let result = (|| {
            let mut inner = self.quiesced()?;
            let Inner { store, state, .. } = &mut *inner;
            if let Some(store) = store.as_mut() {
                let key = store.key();
                *state = Arc::new(checkpoint_run(
                    store,
                    state,
                    key,
                    self.limits.receipt_expired_horizon_seconds,
                )?);
            }
            Ok(())
        })();
        let audit = self.record_event(session, "checkpoint", result.is_ok());
        if result.is_ok() {
            audit.map_err(|_| Error::CommitUnknown)?;
        }
        result
    }
    pub fn backup(&self, session: &Session, destination: &Path) -> Result<()> {
        self.require_writable()?;
        self.admin(session)?;
        let result = (|| {
            let mut inner = self.quiesced()?;
            let Inner {
                store,
                state,
                audit,
                ..
            } = &mut *inner;
            let checkpointed = store.as_mut().ok_or(Error::StorageUnavailable)?;
            let key = checkpointed.key();
            *state = Arc::new(checkpoint_run(
                checkpointed,
                state,
                key,
                self.limits.receipt_expired_horizon_seconds,
            )?);
            let store = store.as_mut().ok_or(Error::StorageUnavailable)?;
            store.backup_with(destination, |destination| {
                audit
                    .backup(&destination.join("audit"))
                    .map_err(|_| storage::StorageError::Unavailable("audit backup".into()))
            })?;
            Ok(())
        })();
        let audit = self.record_event(session, "backup", result.is_ok());
        if result.is_ok() {
            audit.map_err(|_| Error::CommitUnknown)?;
        }
        result
    }
    pub fn rotate_key(&self, session: &Session, key: [u8; 32]) -> Result<()> {
        self.require_writable()?;
        self.admin(session)?;
        let result = (|| {
            let mut inner = self.quiesced()?;
            // The run is rewritten under the new key with the snapshot, as one generation.
            let Inner { store, state, .. } = &mut *inner;
            let result = checkpoint_run(
                store.as_mut().ok_or(Error::StorageUnavailable)?,
                state,
                key,
                self.limits.receipt_expired_horizon_seconds,
            );
            match result {
                Ok(next) => {
                    *state = Arc::new(next);
                    Ok(())
                }
                Err(error) => {
                    inner.stopped = true;
                    Err(error)
                }
            }
        })();
        let audit = self.record_event(session, "key_rotation", result.is_ok());
        if result.is_ok() {
            audit.map_err(|_| Error::CommitUnknown)?;
        }
        result
    }
    /// Arms a one-shot fault in the audit log, as `inject_storage_fault` does for the data log.
    #[cfg(any(test, feature = "simulation"))]
    pub fn inject_audit_fault(&self, point: Option<storage::FaultPoint>) -> Result<()> {
        self.settled()?.audit.set_fault(point);
        Ok(())
    }
    #[cfg(any(test, feature = "simulation"))]
    pub fn inject_storage_fault(&self, point: Option<storage::FaultPoint>) -> Result<()> {
        let mut inner = self.quiesced()?;
        inner
            .store
            .as_mut()
            .ok_or(Error::StorageUnavailable)?
            .set_fault(point);
        Ok(())
    }
    fn admin(&self, s: &Session) -> Result<()> {
        if s.database == self.incarnation && s.admin && s.valid() {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
    /// The newest retained audit events, oldest first, up to `MAX_AUDIT_READ`.
    pub fn audit(&self, s: &Session) -> Result<Vec<AuditEvent>> {
        self.audit_query(s, &AuditQuery::default())
    }
    pub fn audit_query(&self, s: &Session, query: &AuditQuery) -> Result<Vec<AuditEvent>> {
        self.admin(s)?;
        let inner = self.settled()?;
        inner.audit.read(query, &self.limits, now())
    }
    /// Trusted adapter audit entry; operation names are fixed metadata, never client payloads.
    pub fn record_event(&self, s: &Session, operation: &str, success: bool) -> Result<()> {
        self.record_event_detail(s, operation, success, None)
    }
    /// As `record_event`, with fixed adapter metadata such as a coalesced failure count.
    ///
    /// The event goes straight to the audit log and is synced before this returns; it is not
    /// a commit. A write or sync of unknown outcome stops writes, as a commit's would.
    /// ponytail: the sync runs under the commit lock; these events are rare (coalesced
    /// failures, logins, administration), so batching them with group commit can wait.
    pub fn record_event_detail(
        &self,
        s: &Session,
        operation: &str,
        success: bool,
        detail: Option<String>,
    ) -> Result<()> {
        self.require_writable()?;
        if !matches!(
            operation,
            "authentication"
                | "authentication_failures"
                | "authorization"
                | "backup"
                | "restore"
                | "checkpoint"
                | "key_rotation"
                | "login"
                | "startup"
        ) {
            return Err(Error::Validation("audit operation".into()));
        }
        if s.database != self.incarnation || !s.valid() {
            return Err(Error::Denied);
        }
        let mut inner = self.settled()?;
        if inner.stopped {
            return Err(Error::StorageUnavailable);
        }
        let event = AuditEvent {
            principal: s.principal.clone(),
            tenant: s.tenant.clone(),
            operation: operation.into(),
            sequence: inner.state.sequence,
            success,
            timestamp_unix: now(),
            detail,
        };
        let now = now();
        let result = inner
            .audit
            .append(&[event], &self.limits, now)
            .and_then(|()| inner.audit.sync())
            .and_then(|()| inner.audit.compact_if_due(&self.limits, now));
        if result.is_err() && inner.audit.is_poisoned() {
            inner.stopped = true;
        }
        result
    }
    pub fn status(&self, s: &Session) -> Result<DatabaseStatus> {
        self.admin(s)?;
        let i = self.inner.lock().map_err(|_| Error::StorageUnavailable)?;
        Ok(DatabaseStatus {
            sequence: i.state.sequence,
            tables: i.state.tables.len(),
            records: i.state.records.len()?,
            ready: !i.stopped,
            experimental_format: object_storage::format_version(&i.state),
        })
    }
    /// The open-time check: every record changed since the last run checkpoint (all of them
    /// before the first) is checked row by row, and the catalog is checked. Records in the run
    /// were checked when they were written, and every block is authenticated as it is read;
    /// the cross-row unique, foreign key and edge checks are left to `check_integrity`.
    pub fn check_changes(&self) -> Result<()> {
        let i = self.inner.lock().map_err(|_| Error::StorageUnavailable)?;
        for (identity, r) in i.state.records.changed() {
            check_record(&i.state, &identity, &r)?;
        }
        check_catalog(&i.state)
    }
    /// The full check: every record row by row, the catalog, and every unique, foreign key
    /// and edge constraint across rows. Reads every record, streaming; for administration
    /// and after a restore.
    pub fn check_integrity(&self) -> Result<()> {
        let i = self.inner.lock().map_err(|_| Error::StorageUnavailable)?;
        for entry in i.state.records.iter() {
            let (identity, r) = entry?;
            check_record(&i.state, &identity, &r)?;
        }
        check_catalog(&i.state)?;
        for t in i.state.tables.values() {
            let rows = || {
                i.state
                    .records
                    .values()
                    .filter(|r| r.as_ref().is_err() || r.as_ref().is_ok_and(|r| r.table == t.name))
            };
            for columns in &t.unique {
                let mut seen = BTreeSet::new();
                for r in rows() {
                    let r = r?;
                    let key = columns
                        .iter()
                        .map(|c| r.row.get(c).cloned().ok_or(Error::Corruption))
                        .collect::<Result<Vec<_>>>()?;
                    if !key.contains(&Value::Null)
                        && !seen.insert((r.tenant.clone(), encode_key(&key)?))
                    {
                        return Err(Error::Corruption);
                    }
                }
            }
            for fk in &t.foreign_keys {
                let mut parents = BTreeSet::new();
                for r in i.state.records.values() {
                    let r = r?;
                    if r.table != fk.parent_table {
                        continue;
                    }
                    let key = fk
                        .parent_columns
                        .iter()
                        .map(|c| r.row.get(c).cloned().ok_or(Error::Corruption))
                        .collect::<Result<Vec<_>>>()?;
                    if !key.contains(&Value::Null) {
                        parents.insert((r.tenant.clone(), encode_key(&key)?));
                    }
                }
                for r in rows() {
                    let r = r?;
                    let key = fk
                        .columns
                        .iter()
                        .map(|c| r.row.get(c).cloned().ok_or(Error::Corruption))
                        .collect::<Result<Vec<_>>>()?;
                    if !key.contains(&Value::Null)
                        && !parents.contains(&(r.tenant.clone(), encode_key(&key)?))
                    {
                        return Err(Error::Corruption);
                    }
                }
            }
            if let Some(edge) = &t.edge {
                for (parent, columns) in [
                    (&edge.from_table, &edge.from_columns),
                    (&edge.to_table, &edge.to_columns),
                ] {
                    let parent = i.state.tables.get(parent).ok_or(Error::Corruption)?;
                    for r in rows() {
                        let r = r?;
                        let key = columns
                            .iter()
                            .map(|c| r.row.get(c).cloned().ok_or(Error::Corruption))
                            .collect::<Result<Vec<_>>>()?;
                        if !i
                            .state
                            .records
                            .contains_key(&record_key(parent, &r.tenant, &key)?)?
                        {
                            return Err(Error::Corruption);
                        }
                    }
                }
            }
        }
        // Derived entries, saved with runs and kept current through the funnel, must equal a
        // fresh derivation from the records. Postings compare by what they score.
        let totals = build_totals(&i.state)?;
        let scores = |t: &Totals| {
            t.impacts
                .iter()
                .map(|(entry, held)| {
                    let held: Vec<_> = held
                        .iter()
                        .map(|(k, v)| (k.clone(), v.packed, v.positions))
                        .collect();
                    (entry.clone(), held)
                })
                .collect::<Vec<_>>()
        };
        if !i.state.access.same_entries(&build_access(&i.state)?)?
            || i.state.access.bytes() != i.state.access.bytes_recomputed()
            || i.state.text_stats != build_text_stats(&i.state)?
            || i.state.totals.impact_bytes != impact_bytes(&i.state.totals.impacts)
            || i.state.totals.impact_bytes > i.state.totals.impact_limit
            || i.state.records.hot_bytes() != i.state.records.hot_bytes_recomputed()
            || i.state.totals.expiring != totals.expiring
            || i.state.totals.rows != totals.rows
            || if i.state.totals.impacts_disabled {
                !i.state.totals.impacts.is_empty()
            } else {
                totals.impacts_disabled || scores(&i.state.totals) != scores(&totals)
            }
        {
            return Err(Error::Corruption);
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseStatus {
    pub sequence: u64,
    pub tables: usize,
    pub records: usize,
    pub ready: bool,
    pub experimental_format: u16,
}
impl PartialEq for Derived {
    fn eq(&self, o: &Self) -> bool {
        self.ordered == o.ordered
            && self.terms == o.terms
            && self.lengths == o.lengths
            && self.adjacency == o.adjacency
    }
}

fn durable_state(s: &State) -> State {
    let mut s = s.clone();
    let tables = s.tables.clone();
    s.records.retain(|_, r| {
        tables
            .get(&r.table)
            .is_some_and(|t| t.storage == StoragePolicy::Durable)
    });
    s.receipts.retain_durable();
    s
}
/// Opens the audit log under `<database>/audit`, creating its key on first use and moving any
/// events an older format kept inside the state into it.
///
/// The key lives in the state, so it is made durable by a checkpoint before anything the log
/// holds can be relied on. A log left by a first open that stopped before that checkpoint
/// holds nothing acknowledged (only copies of events still in the state) and is replaced.
fn open_audit(
    filesystem: &Arc<dyn storage::FileSystem>,
    path: &Path,
    store: &mut storage::Store,
    state: &mut State,
) -> Result<AuditLog> {
    let directory = path.join("audit");
    let created = state.audit_key.is_none();
    let key = match state.audit_key {
        Some(key) => key,
        None => {
            if filesystem.exists(&directory) {
                filesystem
                    .remove_dir_all(&directory)
                    .map_err(|_| Error::StorageUnavailable)?;
            }
            let mut key = [0; 32];
            getrandom::getrandom(&mut key).map_err(|_| Error::StorageUnavailable)?;
            state.audit_key = Some(key);
            key
        }
    };
    let mut audit = AuditLog::open(filesystem.clone(), &directory, key)?;
    let migrating = !state.legacy_audit.is_empty();
    if migrating {
        // A migration interrupted before its checkpoint left a prefix of these behind.
        let last = audit.last_sequence()?;
        let moved: Vec<_> = std::mem::take(&mut state.legacy_audit)
            .into_iter()
            .filter(|e| last.is_none_or(|last| e.sequence > last))
            .collect();
        for chunk in moved.chunks(1024) {
            audit.append(chunk, &Limits::default(), 0)?;
        }
        audit.sync()?;
    }
    if created || migrating {
        let durable = durable_state(state);
        store.checkpoint_with(|writer| {
            serde_json::to_writer(writer, &state_snapshot(&durable)).map_err(std::io::Error::other)
        })?;
    }
    Ok(audit)
}
/// One record: it fits its table, its identity follows from its key, only memory-only rows
/// expire, and its stored derived entries are what its row derives.
fn check_record(state: &State, identity: &Identity, r: &StoredRow) -> Result<()> {
    let t = state.tables.get(&r.table).ok_or(Error::Corruption)?;
    t.validate(&r.row).map_err(|_| Error::Corruption)?;
    if t.key(&r.row)? != r.key || record_key(t, &r.tenant, &r.key)? != *identity {
        return Err(Error::Corruption);
    }
    if (t.storage == StoragePolicy::Durable && r.expires_unix_ms.is_some())
        || related::derive_row(state, t, &r.tenant, &r.row)?.0 != r.derived
    {
        return Err(Error::Corruption);
    }
    Ok(())
}

/// Namespaces and table names are well formed and agree.
fn check_catalog(state: &State) -> Result<()> {
    if !state.namespaces.contains("public") || state.namespaces.iter().any(|n| !valid_name(n)) {
        return Err(Error::Corruption);
    }
    for t in state.tables.values() {
        if !state.namespaces.contains(&t.namespace)
            || namespaces::canonical(&t.namespace, t.name.rsplit('.').next().unwrap_or_default())
                .map_err(|_| Error::Corruption)?
                != t.name
        {
            return Err(Error::Corruption);
        }
    }
    Ok(())
}

/// Writes the durable records changed in memory into a new sorted run and installs it with
/// a snapshot of everything else, as one generation, encrypted under `key`. Returns the
/// state to publish: the same records, the durable ones now read from the runs. Memory-only
/// rows never reach a run and stay in memory. Rows stream from the merged layers into the
/// file, so memory does not grow with the data.
///
/// Tiered: the changes since the last run checkpoint become the newest run, merged with
/// the newest existing runs only while they are no more than twice its size, so run sizes
/// grow geometrically and a record is rewritten about log2(data / changes) times, not at
/// every checkpoint. A new key rewrites every run under it.
fn checkpoint_run(
    store: &mut storage::Store,
    state: &State,
    key: [u8; 32],
    horizon: u64,
) -> Result<State> {
    if state.records.runs().len() != store.run_count() {
        return Err(Error::Corruption);
    }
    let rekey = key != store.key();
    let mergeable = state.records.runs().len();
    checkpoint_files(
        state,
        rekey,
        horizon,
        mergeable,
        &mut |run, write| match run {
            // Nothing changed since the runs were written (and, under a new key, there are no
            // runs to rewrite): only the snapshot is new, encrypted under `key`.
            None => store.rotate_key_with(key, write),
            Some((entries, replaced)) => store.checkpoint_with_run(entries, replaced, write, key),
        },
    )?;
    let runs = store.open_runs()?;
    Ok(rebased_state(state, state, runs))
}

/// A run's entries in key order, as a checkpoint streams them into the file.
type RunEntries<'a> =
    Box<dyn Iterator<Item = std::result::Result<storage::runs::Entry, storage::StorageError>> + 'a>;

/// Where a run checkpoint's files go: a new run (its entries, how many of the newest runs it
/// replaces) and a snapshot from the writer, or the snapshot
/// alone when nothing durable changed.
type CheckpointSink<'s> = dyn for<'a> FnMut(
        Option<(RunEntries<'a>, usize)>,
        &'a dyn Fn(&mut dyn std::io::Write) -> std::io::Result<()>,
    ) -> std::result::Result<(), storage::StorageError>
    + 's;

/// Writes `state`'s run checkpoint through `sink`, reading the runs `state` names, and
/// returns how many of them the new run replaces. Touches no lock: it reads only `state`,
/// whose roots are immutable, and the runs, which are never rewritten in place.
fn checkpoint_files(
    state: &State,
    rekey: bool,
    horizon: u64,
    mergeable: usize,
    sink: &mut CheckpointSink<'_>,
) -> Result<usize> {
    // The durable records, and derived entries that describe only them: memory-only rows,
    // always in memory and never in a run, are taken out through the mutation funnel.
    let mut durable = state.clone();
    for (identity, row) in state.records.changed() {
        if state
            .tables
            .get(&row.table)
            .is_some_and(|table| table.storage != StoragePolicy::Durable)
        {
            replace_record(&mut durable, identity, None)?;
        }
    }
    durable.receipts.retain_durable();
    let derived = Derivations {
        access: None,
        text_stats: durable.text_stats.clone(),
        totals: durable.totals.clone(),
    };
    let mut snapshot = durable.clone();
    snapshot.records = Records::new();
    snapshot.access = Access::new();
    // Durable receipts go to the run with the records.
    snapshot.receipts = Receipts::default();
    let receipts = durable.receipts.durable_entries()?;
    // Taking memory-only rows out above hid their keys, and those of rows removed over a
    // run; nothing of theirs may reach a run, not even a key.
    let memory_only = memory_only_tables(state);
    let durable_key =
        |identity: &str| identity_table(identity).is_none_or(|id| !memory_only.contains(&id));
    let pairs = durable
        .access
        .hot_entries()
        .filter(|(pair, _)| durable_key(shared_state::pair_record(pair)))
        .count();
    let changes = durable.records.hot_len() + receipts.len() + pairs;
    let write = |writer: &mut dyn std::io::Write| {
        serde_json::to_writer(writer, &run_snapshot(&snapshot, &derived))
            .map_err(std::io::Error::other)
    };
    let runs = durable.records.runs();
    let sizes: Vec<u64> = runs.iter().map(|run| run.entries()).collect();
    let replaced = if rekey {
        runs.len()
    } else {
        runs_to_merge(
            changes as u64,
            &sizes[..mergeable.min(runs.len())],
            runs.len(),
            storage::MAX_RUNS,
        )
    };
    if changes == 0 && replaced == 0 {
        sink(None, &write)?;
        return Ok(0);
    }
    // The memory layer becomes the newest run, merged with the runs it replaces. Entry keys
    // sort before receipt keys, and both before every record identity, so they lead.
    let delta = durable
        .access
        .hot_entries()
        .filter(move |(pair, _)| durable_key(shared_state::pair_record(pair)))
        .map(|(pair, held)| Ok((format!("{ENTRY_PREFIX}{pair}"), held.then(Vec::new))))
        .chain(receipts.into_iter().map(Ok))
        .chain(
            durable
                .records
                .hot_entries()
                .filter(move |(identity, _)| durable_key(identity))
                .map(|(identity, slot)| {
                    let bytes = slot
                        .as_ref()
                        .map(|row| serde_json::to_vec(&**row))
                        .transpose()
                        .map_err(|error| storage::StorageError::Unavailable(error.to_string()))?;
                    Ok((identity.to_string(), bytes))
                }),
        );
    let mut sources: storage::runs::Sources<'_> = vec![Box::new(delta)];
    for run in &runs[..replaced] {
        sources.push(Box::new(run.range_bounds(
            std::ops::Bound::Unbounded,
            std::ops::Bound::Unbounded,
        )));
    }
    let entries = merged(sources, replaced == runs.len(), horizon);
    sink(Some((Box::new(entries), replaced)), &write)?;
    Ok(replaced)
}

/// Ids of the tables whose rows never leave memory.
fn memory_only_tables(state: &State) -> FastSet<u64> {
    state
        .tables
        .values()
        .filter(|table| table.storage != StoragePolicy::Durable)
        .map(|table| table.id)
        .collect()
}

/// The table a record identity names in its first sixteen hex digits.
fn identity_table(identity: &str) -> Option<u64> {
    u64::from_str_radix(identity.get(..16)?, 16).ok()
}

/// `state` once a run checkpoint of `from` (an earlier or the same state) is installed with
/// `runs`: the same records, entries and receipts, those written out now read from the runs,
/// those changed since `from` still in memory.
fn rebased_state(state: &State, from: &State, runs: Vec<Arc<storage::runs::Run>>) -> State {
    let mut next = state.clone();
    next.receipts = state.receipts.rebased_since(&from.receipts, &runs);
    let memory_only = memory_only_tables(state);
    next.access = state.access.rebased_since(&from.access, &runs, |pair| {
        identity_table(shared_state::pair_record(pair)).is_some_and(|id| memory_only.contains(&id))
    });
    next.records = state.records.rebased_since(&from.records, runs, |row| {
        state
            .tables
            .get(&row.table)
            .is_some_and(|table| table.storage != StoragePolicy::Durable)
    });
    next
}

/// How many of `runs` (the newest it may take, sizes in entries, newest first) are merged
/// into `changes` entries: each next run while it is at most twice the merged size so far,
/// and as many more as keep `count` (all runs) less those taken below `bound`.
fn runs_to_merge(changes: u64, runs: &[u64], count: usize, bound: usize) -> usize {
    let (mut merged, mut k) = (changes, 0);
    while k < runs.len() && (merged.saturating_mul(2) >= runs[k] || count - k >= bound) {
        merged = merged.saturating_add(runs[k]);
        k += 1;
    }
    k
}

/// How many of the newest runs (sizes in entries, newest first) a background merge takes:
/// those through the first tier, from the newest, of `fan_in` runs of like size (each within
/// twice the largest before it in the tier), so an entry is rewritten about once a tier,
/// log base `fan_in` of the runs written, not log base 2. With no tier full, enough to leave
/// fewer than `bound`; under 2, none.
fn tiers_to_merge(runs: &[u64], fan_in: usize, bound: usize) -> usize {
    let (mut start, mut top) = (0, runs.first().copied().unwrap_or(0));
    for k in 1..=runs.len() {
        match runs.get(k) {
            Some(&size) if size <= top.saturating_mul(2) => top = top.max(size),
            next => {
                if k - start >= fan_in {
                    return k;
                }
                (start, top) = (k, next.copied().unwrap_or(0));
            }
        }
    }
    (runs.len() + 2).saturating_sub(bound)
}

/// Runs of like size a background merge waits for. Four, against merging whenever the next
/// run is at most twice the merged size, cut the bytes written at 10M rows by about a third
/// (modelled), for up to about 14 runs rather than 8.
const MERGE_FAN_IN: usize = 4;

/// The runs a background merge leaves behind it at most, so `MAX_RUNS` has room for the
/// runs checkpoints add while a long merge is written.
const MERGE_RUNS: usize = 16;

/// `sources` merged, newest first, for a new run. A merge down to the oldest run (`oldest`)
/// has nothing older for a tombstone to hide. Receipts age as they pass through: expired
/// ones shrink to markers, and markers past the horizon go.
fn merged<'a>(
    sources: storage::runs::Sources<'a>,
    oldest: bool,
    horizon: u64,
) -> impl Iterator<Item = std::result::Result<storage::runs::Entry, storage::StorageError>> + 'a {
    let now = now();
    storage::runs::merge(sources, oldest).filter_map(move |entry| {
        entry
            .and_then(|entry| {
                shared_state::age_receipt(entry, now, horizon)
                    .map_err(|error| storage::StorageError::Corruption(error.to_string()))
            })
            .transpose()
    })
}

/// Older runs merged into one without the commit lock. Checkpoints go on meanwhile, each
/// writing only the changes since the last (and the runs it put in front of these), so a
/// commit never waits for a large merge: a load is held back only to the pace of writing
/// out its own changes.
struct MergeJob {
    merge: storage::Merge,
    work: std::thread::JoinHandle<Result<storage::FileId>>,
}

/// Runs a checkpoint started now may fold into its own: those newer than the merge in
/// flight, or with none, none, unless the run count is at its bound.
fn mergeable(inner: &Inner) -> usize {
    let count = inner.state.records.runs().len();
    match (&inner.merge, &inner.store) {
        (Some(job), Some(store)) => store.runs_before(&job.merge),
        _ if count >= storage::MAX_RUNS => count,
        _ => 0,
    }
}

/// Whether a checkpoint started now could not stay within `MAX_RUNS` without the runs
/// being merged.
fn crowded(inner: &Inner) -> bool {
    inner.merge.is_some()
        && inner.state.records.runs().len() + 1 > storage::MAX_RUNS + mergeable(inner)
}

/// Starts merging the newest runs when tiering asks for it and nothing else is written in
/// the background: right after a checkpoint is installed, so the merge's runs are the
/// newest and checkpoints in flight add only in front of them.
fn start_merge(database: &Database, inner: &mut Inner) {
    if inner.stopped || inner.checkpoint.is_some() || inner.merge.is_some() {
        return;
    }
    let runs = inner.state.records.runs();
    let sizes: Vec<u64> = runs.iter().map(|run| run.entries()).collect();
    let count = tiers_to_merge(&sizes, MERGE_FAN_IN, MERGE_RUNS);
    if count < 2 {
        return;
    }
    let Some(store) = inner.store.as_ref() else {
        return;
    };
    let started = (|| -> Result<MergeJob> {
        let merge = store.begin_merge(count)?;
        let job = (merge.clone(), runs[..count].to_vec());
        let oldest = count == runs.len();
        let horizon = database.limits.receipt_expired_horizon_seconds;
        #[cfg(test)]
        let gate = database.merge_gate.clone();
        let work = std::thread::Builder::new()
            .name("merge".into())
            .spawn(move || {
                #[cfg(test)]
                drop(gate.read());
                let (merge, runs) = job;
                let sources: storage::runs::Sources<'_> =
                    runs.iter()
                        .map(|run| {
                            Box::new(run.range_bounds(
                                std::ops::Bound::Unbounded,
                                std::ops::Bound::Unbounded,
                            )) as _
                        })
                        .collect();
                Ok(merge.write(merged(sources, oldest, horizon))?)
            })
            .map_err(|_| Error::StorageUnavailable)?;
        Ok(MergeJob { merge, work })
    })();
    match started {
        Ok(job) => inner.merge = Some(job),
        Err(_) => inner.stopped = true,
    }
}

/// Installs the background merge once its run is written, or, with `wait`, after waiting
/// for it. Records stay where they are; only the runs that hold them change. A failure
/// stops writes: the runs it merged are still named, and the next open reads them.
fn finish_merge(inner: &mut Inner, wait: bool) -> Result<()> {
    if inner
        .merge
        .as_ref()
        .is_none_or(|job| !wait && !job.work.is_finished())
    {
        return Ok(());
    }
    let job = inner.merge.take().ok_or(Error::StorageUnavailable)?;
    let written = job
        .work
        .join()
        .map_err(|_| Error::StorageUnavailable)
        .and_then(|written| written);
    if inner.stopped {
        return Ok(());
    }
    let installed = written.and_then(|run| {
        let store = inner.store.as_mut().ok_or(Error::StorageUnavailable)?;
        if !store.install_merge(&job.merge, run)? {
            return Ok(None);
        }
        Ok(Some(store.open_runs()?))
    });
    match installed {
        Ok(Some(runs)) => {
            let mut next = (*inner.state).clone();
            next.access.set_cold(&runs);
            next.receipts.set_cold(&runs);
            next.records.set_cold(runs);
            inner.state = Arc::new(next);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => {
            inner.stopped = true;
            Err(error)
        }
    }
}

/// Applies one logged batch. With `maintain`, writes go through the mutation funnel so the
/// derived entries stay current; without, records change alone and are re-derived after.
fn apply_batch(s: &mut State, b: PersistentBatch, maintain: bool) -> Result<()> {
    if let Some(namespaces) = b.namespaces {
        s.namespaces = namespaces.into();
    }
    if b.sequence <= s.sequence {
        return Ok(());
    }
    s.sequence = b.sequence;
    s.catalog_epoch = b.catalog_epoch;
    s.security_epoch = b.security_epoch;
    s.next_id = b.next_id;
    if let Some(t) = b.tables {
        s.tables = t.into();
    }
    if let Some(t) = b.schemas {
        s.schemas = t.into();
    }
    if let Some(t) = b.named_types {
        s.named_types = t.into();
    }
    if let Some(t) = b.storage_connections {
        s.storage_connections = t.into();
    }
    if let Some(namespace) = b.object_namespace {
        s.object_namespace = Some(namespace);
    }
    if let Some(g) = b.grants {
        s.grants = g.into();
    }
    if let Some(r) = b.roles {
        s.roles = r.into();
    }
    if let Some(r) = b.memberships {
        s.memberships = r.into();
    }
    if let Some(r) = b.routine_source_stale {
        s.routine_source_stale = r.into();
    }
    if let Some(r) = b.routine_sources {
        s.routine_sources = r.into();
    }
    if let Some(r) = b.routines {
        s.routines = r.into();
    }
    if let Some(t) = b.triggers {
        s.triggers = t.into();
    }
    for (k, r) in b.writes {
        if maintain {
            let table = match &r {
                Some(row) => Some(row.table.clone()),
                None => s.records.get(&k)?.map(|old| old.table.clone()),
            };
            replace_record(s, k, r)?;
            if let Some(table) = table {
                s.table_versions.insert(table, b.sequence);
            }
        } else if let Some(r) = r {
            s.table_versions.insert(r.table.clone(), b.sequence);
            s.records.insert(k, r)?;
        } else if let Some(r) = s.records.remove(&k)? {
            s.table_versions.insert(r.table.clone(), b.sequence);
        }
    }
    s.receipts
        .insert(b.receipt_scope.into(), Arc::new(b.receipt));
    s.legacy_audit.extend(b.audit);
    if let Some(policy) = b.audit_policy {
        s.audit_policy = policy;
    }
    Ok(())
}

#[derive(Clone)]
struct Savepoint {
    id: u64,
    working: WorkingState,
    /// Persistent set: a savepoint shares it instead of copying every written key.
    writes: imbl::OrdSet<Identity>,
    write_tables: BTreeSet<String>,
    mode: Option<StoragePolicy>,
    metadata: bool,
    security: bool,
    routine_metadata: bool,
    bytes: usize,
    pending_files: BTreeMap<String, object_storage::PendingFile>,
}
pub struct Transaction {
    database: Database,
    namespace: String,
    pub(crate) session: Session,
    snapshot: Arc<State>,
    working: WorkingState,
    read_tables: BTreeSet<String>,
    read_records: BTreeSet<Identity>,
    /// Key ranges read, by table: checked against the recent-writes window at commit. A
    /// range read of a table already fenced whole is not kept.
    read_ranges: Vec<(String, std::ops::Bound<Identity>, std::ops::Bound<Identity>)>,
    read_record_bytes: usize,
    writes: imbl::OrdSet<Identity>,
    write_tables: BTreeSet<String>,
    mode: Option<StoragePolicy>,
    metadata: bool,
    security: bool,
    routine_metadata: bool,
    failed: bool,
    savepoints: Vec<Savepoint>,
    pub(crate) control: Provenance,
    depth: usize,
    started: Instant,
    statement_started: Instant,
    work: u64,
    /// `work` when the clocks were last read; see `deadline_checkpoint`.
    clocks_read_at: u64,
    bytes: usize,
    cancelled: Arc<AtomicBool>,
    active_triggers: Vec<String>,
    pub(crate) call_depth: usize,
    pub(crate) evaluation_depth: usize,
    /// The instant NOW() reports, read once so a transaction sees one time.
    pub(crate) clock: Option<i64>,
    /// Regular expressions compiled in this transaction, by source and case flag.
    pub(crate) regexes: BTreeMap<(String, bool), regex::Regex>,
    pub(crate) routine_steps: u64,
    request_digest: Option<[u8; 32]>,
    audit_operation: Option<String>,
    audit_success: bool,
    /// Set while a delete applies referential actions; constraints are checked once at the end.
    deferred_constraints: bool,
    pending_files: BTreeMap<String, object_storage::PendingFile>,
    /// Scores of the last SQL search query; see `search_score`.
    search_memo: Option<SearchMemo>,
    /// Row policy of the table the current statement is reading; see `row_policy`.
    policy_memo: Option<(String, bool, u32, Arc<AccessPolicy>)>,
}
impl Transaction {
    pub fn bind_request_digest(&mut self, digest: [u8; 32]) {
        self.request_digest = Some(digest);
    }
    pub fn has_writes(&self) -> bool {
        !self.writes.is_empty() || self.metadata || self.security || self.routine_metadata
    }
    pub fn tenant(&self) -> &str {
        &self.session.tenant
    }
    pub fn cancellation(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn limits(&self) -> &Limits {
        &self.database.limits
    }
    pub fn charge(&mut self, work: u64) -> Result<()> {
        self.charge_work(work, true)
    }
    /// The check on entering a scope that runs once per row. Failure and cancellation are
    /// always seen; the clocks are read only once 1,024 units of work have been charged
    /// since they were last read, because the previous scope read them as it returned.
    pub(crate) fn deadline_checkpoint(&mut self) -> Result<()> {
        let due = self.work.wrapping_sub(self.clocks_read_at) >= 1024;
        self.charge_work(0, due)
    }
    pub(crate) fn charge_work(&mut self, work: u64, check_clocks: bool) -> Result<()> {
        if self.failed {
            return Err(Error::TransactionFailed);
        }
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        // Reading the clock costs more than most charged steps: look at explicit checkpoints
        // (zero work) and whenever the running total crosses a multiple of 1,024.
        let check_clocks =
            check_clocks && (work == 0 || self.work >> 10 != self.work.saturating_add(work) >> 10);
        if check_clocks {
            // One reading serves both deadlines.
            let now = Instant::now();
            self.clocks_read_at = self.work;
            if now.duration_since(self.started)
                > Duration::from_millis(self.database.limits.transaction_ms)
            {
                return Err(Error::SnapshotExpired);
            }
            if self.depth > 0
                && now.duration_since(self.statement_started)
                    > Duration::from_millis(self.database.limits.statement_ms)
            {
                return Err(Error::ResourceLimit("statement deadline".into()));
            }
        }
        self.work = self
            .work
            .checked_add(work)
            .ok_or_else(|| Error::ResourceLimit("work".into()))?;
        if self.work > 10_000_000 {
            return Err(Error::ResourceLimit("execution work".into()));
        }
        Ok(())
    }
    pub fn observe_control(&mut self, p: Provenance) {
        self.control = self.control.union(p);
    }
    fn check_epoch(&self) -> Result<()> {
        if !self.session.valid() {
            return Err(Error::Denied);
        }
        let i = self
            .database
            .inner
            .lock()
            .map_err(|_| Error::StorageUnavailable)?;
        if i.stopped {
            return Err(Error::StorageUnavailable);
        }
        if i.state.security_epoch != self.snapshot.security_epoch {
            return Err(Error::Denied);
        }
        Ok(())
    }
    fn policy(&self, table: &str, write: bool) -> Result<AccessPolicy> {
        self.check_epoch()?;
        if write {
            self.database.require_writable()?;
        }
        if self.session.admin {
            return Ok(AccessPolicy {
                read: true,
                write: true,
                ..AccessPolicy::default()
            });
        }
        self.effective_policy(table, write)
    }
    pub fn check_field(&self, table: &str, field: &str) -> Result<()> {
        let t = self.table(table)?;
        let p = self.policy(table, false)?;
        if t.hidden_fields.contains(field)
            || p.denied_fields.contains(field)
            || p.denied_paths.contains_key(field)
        {
            Err(Error::Denied)
        } else if t.columns.iter().any(|c| c.name == field) {
            Ok(())
        } else {
            Err(Error::Validation("unknown field".into()))
        }
    }
    pub fn table(&self, name: &str) -> Result<Table> {
        self.working
            .tables
            .get(name)
            .cloned()
            .ok_or(Error::NotFound)
    }
    pub fn readable_table(&self, name: &str) -> Result<Table> {
        self.policy(name, false)?;
        self.table(name)
    }
    pub fn tables(&self) -> Vec<Table> {
        self.working
            .tables
            .values()
            .filter(|t| self.policy(&t.name, false).is_ok())
            .cloned()
            .collect()
    }
    pub fn catalog(&self) -> Result<Vec<crate::wire::TableInfo>> {
        self.check_epoch()?;
        Ok(self
            .tables()
            .into_iter()
            .map(|table| {
                let columns: Vec<_> = table
                    .columns
                    .iter()
                    .filter(|column| self.check_field(&table.name, &column.name).is_ok())
                    .map(|column| crate::wire::ColumnInfo {
                        name: column.name.clone(),
                        data_type: match &column.data_type {
                            DataType::Bool => "Bool".into(),
                            DataType::Int => "Int".into(),
                            DataType::Decimal { precision, scale } => {
                                format!("Decimal({precision},{scale})")
                            }
                            DataType::Float => "Float".into(),
                            DataType::Text => "Text".into(),
                            DataType::Bytes => "Bytes".into(),
                            DataType::ObjectStorage { .. } => "ObjectStorage".into(),
                            DataType::Uuid => "Uuid".into(),
                            DataType::Timestamp => "Timestamp".into(),
                            DataType::Array(_) => "Array".into(),
                            DataType::Enum(_) => "Enum".into(),
                            DataType::Json { .. } => "Json".into(),
                            DataType::Domain { .. } => "Domain".into(),
                            DataType::Interval => "Interval".into(),
                            DataType::Date => "Date".into(),
                            DataType::Time => "Time".into(),
                        },
                        nullable: column.nullable,
                    })
                    .collect();
                // A partial composite key must never be mistaken for a unique record key.
                let primary_key = if table
                    .primary_key
                    .iter()
                    .all(|key| columns.iter().any(|column| &column.name == key))
                {
                    table.primary_key
                } else {
                    Vec::new()
                };
                crate::wire::TableInfo {
                    namespace: table.namespace,
                    name: table.name,
                    columns,
                    primary_key,
                    storage: table.storage,
                }
            })
            .collect())
    }
    pub fn statement<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.check_epoch()?;
        self.charge(0)?;
        let outer = self.depth == 0;
        if outer {
            self.control = Provenance::Durable;
            self.statement_started = Instant::now();
            self.search_memo = None;
            self.policy_memo = None;
        }
        let point = self.capture(0);
        self.depth += 1;
        let mut result = f(self);
        if result.is_ok() && self.database.read_only && self.has_writes() {
            result = Err(Error::Unsupported("system catalog is read-only".into()));
        }
        if result.is_ok()
            && let Err(error) = self.check_epoch()
        {
            result = Err(error);
        }
        self.depth -= 1;
        if result.is_err() {
            self.restore(point);
            self.failed = true;
        }
        if outer {
            self.control = Provenance::Durable;
            self.search_memo = None;
            self.policy_memo = None;
        }
        result
    }
    fn capture(&self, id: u64) -> Savepoint {
        Savepoint {
            id,
            working: self.working.clone(),
            writes: self.writes.clone(),
            write_tables: self.write_tables.clone(),
            mode: self.mode,
            metadata: self.metadata,
            security: self.security,
            routine_metadata: self.routine_metadata,
            bytes: self.bytes,
            pending_files: self.pending_files.clone(),
        }
    }
    fn restore(&mut self, s: Savepoint) {
        self.working = s.working;
        self.policy_memo = None;
        self.writes = s.writes;
        self.write_tables = s.write_tables;
        self.mode = s.mode;
        self.metadata = s.metadata;
        self.security = s.security;
        self.routine_metadata = s.routine_metadata;
        self.bytes = s.bytes;
        self.pending_files = s.pending_files;
    }
    pub fn savepoint(&mut self) -> u64 {
        let id = self.savepoints.last().map_or(1, |s| s.id + 1);
        self.savepoints.push(self.capture(id));
        id
    }
    pub fn rollback_to(&mut self, id: u64) -> Result<()> {
        let i = self
            .savepoints
            .iter()
            .position(|s| s.id == id)
            .ok_or(Error::NotFound)?;
        let s = self.savepoints[i].clone();
        self.restore(s);
        self.savepoints.truncate(i + 1);
        self.failed = false;
        Ok(())
    }
    pub fn rollback(self) -> Result<()> {
        Ok(())
    }
    fn durable_effect(&mut self, p: Provenance, policy: StoragePolicy) -> Result<()> {
        self.database.require_writable()?;
        if self.control.union(p) == Provenance::Volatile && policy == StoragePolicy::Durable {
            return Err(Error::VolatilePersistence);
        }
        if self.mode.is_some_and(|m| m != policy) {
            return Err(Error::MixedDurability);
        }
        self.mode = Some(policy);
        Ok(())
    }
    pub fn create_table(&mut self, mut table: Table) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            tx.normalize_collection(&mut table)?;
            if !namespaces::valid_collection_name(&table.name)
                || table.primary_key.is_empty()
                || tx.working.tables.contains_key(&table.name)
            {
                return Err(Error::Constraint);
            }
            let mut fields = BTreeSet::new();
            for c in &table.columns {
                if c.name == "__edge_id" || !valid_name(&c.name) {
                    return Err(Error::Unsupported(
                        "column identifiers must be ASCII letters, digits, underscore".into(),
                    ));
                }
                validate_type_definition(&c.data_type, 0)?;
                if !fields.insert(c.name.clone()) {
                    return Err(Error::Constraint);
                }
                if let DataType::Json { schema: Some(s) } = &c.data_type {
                    crate::json::validate_schema_definition(s)?;
                }
            }
            if table.primary_key.iter().any(|c| !fields.contains(c))
                || table.unique.iter().flatten().any(|c| !fields.contains(c))
            {
                return Err(Error::Validation("constraint column".into()));
            }
            for f in &table.foreign_keys {
                let parent = tx.table(&f.parent_table)?;
                if parent.storage != table.storage
                    || f.columns.is_empty()
                    || f.columns.len() != f.parent_columns.len()
                {
                    return Err(Error::Validation("foreign-key storage or arity".into()));
                }
                if f.parent_columns != parent.primary_key
                    && !parent.unique.contains(&f.parent_columns)
                {
                    return Err(Error::Validation(
                        "foreign-key target must be unique".into(),
                    ));
                }
                for (local, remote) in f.columns.iter().zip(&f.parent_columns) {
                    let a = table
                        .columns
                        .iter()
                        .find(|c| &c.name == local)
                        .ok_or_else(|| Error::Validation("foreign-key local column".into()))?;
                    let b = parent
                        .columns
                        .iter()
                        .find(|c| &c.name == remote)
                        .ok_or_else(|| Error::Validation("foreign-key parent column".into()))?;
                    if a.data_type != b.data_type {
                        return Err(Error::Validation("foreign-key type mismatch".into()));
                    }
                }
            }
            if let Some(edge) = &table.edge {
                for (parent, columns) in [
                    (&edge.from_table, &edge.from_columns),
                    (&edge.to_table, &edge.to_columns),
                ] {
                    let p = tx.table(parent)?;
                    if p.storage != table.storage || columns.len() != p.primary_key.len() {
                        return Err(Error::Validation("edge endpoint arity or storage".into()));
                    }
                    for (local, remote) in columns.iter().zip(&p.primary_key) {
                        let a = table
                            .columns
                            .iter()
                            .find(|c| &c.name == local)
                            .ok_or_else(|| Error::Validation("edge endpoint column".into()))?;
                        let b = p
                            .columns
                            .iter()
                            .find(|c| &c.name == remote)
                            .ok_or(Error::Constraint)?;
                        if a.data_type != b.data_type || a.nullable {
                            return Err(Error::Validation(
                                "edge endpoint type or nullability".into(),
                            ));
                        }
                    }
                }
            }
            validate_referential_actions(&table)?;
            validate_initial_indexes(&mut table)?;
            tx.working.next_id += 1;
            table.id = tx.working.next_id;
            tx.working.tables.insert(table.name.clone(), table);
            tx.check_relations()?;
            tx.metadata = true;
            Ok(())
        })
    }
    /// Sets which commits leave an audit event. Administrators only; it is a security change,
    /// published and audited with the commit that makes it.
    pub fn set_audit_policy(&mut self, policy: AuditPolicy) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            tx.working.audit_policy = policy;
            tx.security = true;
            Ok(())
        })
    }
    pub fn audit_policy(&self) -> AuditPolicy {
        self.working.audit_policy
    }
    pub fn grant(
        &mut self,
        principal: &str,
        tenant: &str,
        table: &str,
        policy: AccessPolicy,
    ) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            if let Some(name) = table.strip_prefix("@routine:") {
                tx.routine(name)?;
            } else {
                tx.table(table)?;
                if policy.write
                    && (policy.using.is_some() || !policy.read)
                    && !policy.constraint_probe
                {
                    return Err(Error::Validation(
                        "filtered write grants require explicit constraint_probe permission".into(),
                    ));
                }
            }
            tx.working
                .grants
                .entry(scope(principal, tenant))
                .or_default()
                .insert(table.into(), policy);
            tx.security = true;
            Ok(())
        })
    }
    pub fn create_index(&mut self, table: &str, mut index: OrderedIndex) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let mut t = tx.table(table)?;
            if !valid_name(&index.name)
                || index_exists(&t, &index.name)
                || index.columns.is_empty()
                || index
                    .columns
                    .iter()
                    .any(|c| !t.columns.iter().any(|f| &f.name == c))
            {
                return Err(Error::Constraint);
            }
            index.state = IndexState::Ready;
            if index.unique {
                t.unique.push(index.columns.clone());
            }
            t.indexes.push(index);
            t.version += 1;
            tx.rebuild_table(t)
        })
    }
    pub fn create_search_index(&mut self, table: &str, mut index: SearchIndex) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            search::normalize_index(&mut index)?;
            let mut t = tx.table(table)?;
            if !valid_name(&index.name)
                || index_exists(&t, &index.name)
                || index.fields.is_empty()
                || index.fields.values().any(|w| !w.is_finite() || *w <= 0.0)
                || !index.k1.is_finite()
                || index.k1 <= 0.0
                || !index.b.is_finite()
                || !(0.0..=1.0).contains(&index.b)
                || t.search.iter().any(|i| i.name == index.name)
            {
                return Err(Error::Validation("search index definition".into()));
            }
            // Related fields are checked with the relations, once the index is in place.
            for f in index
                .fields
                .keys()
                .filter(|f| related::related_field(f).is_none())
            {
                if !t
                    .columns
                    .iter()
                    .any(|c| &c.name == f && c.data_type == DataType::Text)
                {
                    return Err(Error::Validation("search text field".into()));
                }
            }
            search::validate_settings(&t.columns, &mut index)?;
            t.search.push(index);
            t.version += 1;
            tx.rebuild_table(t)
        })
    }
    /// Replaces how structured requests use a search index. Settings are query-time only,
    /// so this rewrites the catalog entry and no record or posting.
    pub fn update_search_settings(
        &mut self,
        table: &str,
        index: &str,
        settings: SearchSettings,
    ) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let mut t = tx.table(table)?;
            let columns = t.columns.clone();
            let stored = t
                .search
                .iter_mut()
                .find(|i| i.name == index)
                .ok_or(Error::NotFound)?;
            stored.settings = settings;
            search::validate_settings(&columns, stored)?;
            t.version += 1;
            tx.read_tables.insert(t.name.clone());
            tx.working.tables.insert(t.name.clone(), t);
            tx.metadata = true;
            Ok(())
        })
    }
    pub fn create_json_index(&mut self, table: &str, mut index: JsonPathIndex) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let mut t = tx.table(table)?;
            if !valid_name(&index.name)
                || index_exists(&t, &index.name)
                || !t
                    .columns
                    .iter()
                    .any(|c| c.name == index.field && matches!(c.data_type, DataType::Json { .. }))
            {
                return Err(Error::Validation("JSON index definition".into()));
            }
            crate::json_path(&serde_json::Value::Null, &index.path)?;
            index.state = IndexState::Ready;
            t.json_indexes.push(index);
            t.version += 1;
            tx.rebuild_table(t)
        })
    }
    pub fn drop_index(&mut self, table: &str, name: &str) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let mut t = tx.table(table)?;
            let before = t.indexes.len() + t.json_indexes.len() + t.search.len();
            if let Some(i) = t.indexes.iter().find(|i| i.name == name && i.unique) {
                let cols = i.columns.clone();
                if tx.working.tables.values().any(|child| {
                    child
                        .foreign_keys
                        .iter()
                        .any(|f| f.parent_table == table && f.parent_columns == cols)
                }) {
                    return Err(Error::Constraint);
                }
                if let Some(position) = t.unique.iter().rposition(|u| *u == cols) {
                    t.unique.remove(position);
                }
            }
            t.indexes.retain(|i| i.name != name);
            t.json_indexes.retain(|i| i.name != name);
            t.search.retain(|i| i.name != name);
            if before == t.indexes.len() + t.json_indexes.len() + t.search.len() {
                return Err(Error::NotFound);
            }
            t.version += 1;
            tx.rebuild_table(t)
        })
    }
    pub fn rebuild_index(&mut self, table: &str) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let mut t = tx.table(table)?;
            t.version += 1;
            tx.rebuild_table(t)
        })
    }
    pub fn migrate_json_schema(
        &mut self,
        table: &str,
        field: &str,
        name: &str,
        version: u64,
    ) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let s = tx.json_schema(name, version)?;
            let mut t = tx.table(table)?;
            let c = t
                .columns
                .iter_mut()
                .find(|c| c.name == field)
                .ok_or(Error::NotFound)?;
            if !matches!(c.data_type, DataType::Json { .. }) {
                return Err(Error::Validation("not a JSON column".into()));
            }
            c.data_type = DataType::Json { schema: Some(s) };
            for r in tx.working.records.values() {
                let r = r?;
                if r.table == table {
                    t.validate(&r.row)?;
                }
            }
            t.version += 1;
            tx.rebuild_table(t)
        })
    }
    fn rebuild_table(&mut self, t: Table) -> Result<()> {
        self.read_tables.insert(t.name.clone());
        self.working.tables.insert(t.name.clone(), t.clone());
        let mut keys = Vec::new();
        for entry in self.working.records.iter() {
            let (k, r) = entry?;
            if r.table == t.name {
                keys.push(k);
            }
        }
        for k in keys {
            let mut r = (*self.working.records.get(&k)?.ok_or(Error::Corruption)?).clone();
            r.derived = self.derive_written(&t, &r.tenant, &r.row)?;
            r.version = self.snapshot.sequence.saturating_add(1);
            self.working.records.insert(k.clone(), Arc::new(r))?;
            self.writes.insert(k);
        }
        self.working.access = build_access(&self.working)?;
        self.working.text_stats = build_text_stats(&self.working)?;
        self.working.totals = build_totals(&self.working)?;
        self.metadata = true;
        self.validate_all_constraints()?;
        Ok(())
    }
    fn authorized(&mut self, t: &Table, r: &StoredRow, write: bool) -> Result<Option<LabeledRow>> {
        if r.tenant != self.session.tenant {
            return Ok(None);
        }
        let policy = self.row_policy(&t.name, write)?;
        self.authorized_projected(t, r, &policy, None)
    }
    /// Whether this session may write `r`: what `authorized(.., true)` decides, without
    /// building the row when no row policy or denied path has to read it.
    fn writable(&mut self, t: &Table, r: &StoredRow) -> Result<bool> {
        if r.tenant != self.session.tenant {
            return Ok(false);
        }
        let policy = self.row_policy(&t.name, true)?;
        if policy.using.is_none() && policy.denied_paths.is_empty() {
            return Ok(true);
        }
        Ok(self.authorized_projected(t, r, &policy, None)?.is_some())
    }
    /// The policy for the rows of one table inside a statement. Grants cannot change under a
    /// statement that has not edited them, so the policy is resolved once per table; the
    /// session and security epoch are rechecked every 1,024 rows and when the statement ends.
    fn row_policy(&mut self, table: &str, write: bool) -> Result<Arc<AccessPolicy>> {
        if self.depth > 0
            && !self.security
            && let Some((name, mode, uses, policy)) = &mut self.policy_memo
            && name == table
            && *mode == write
            && *uses < 1024
        {
            *uses += 1;
            return Ok(policy.clone());
        }
        let policy = Arc::new(self.policy(table, write)?);
        self.policy_memo = Some((table.into(), write, 0, policy.clone()));
        Ok(policy)
    }
    fn authorized_projected(
        &mut self,
        t: &Table,
        r: &StoredRow,
        p: &AccessPolicy,
        fields: Option<&BTreeSet<String>>,
    ) -> Result<Option<LabeledRow>> {
        if r.tenant != self.session.tenant {
            return Ok(None);
        }
        let provenance = t.storage.provenance();
        let mut row = LabeledRow {
            fields: r
                .row
                .iter()
                .filter(|(name, _)| {
                    p.using.is_some()
                        || !p.denied_paths.is_empty()
                        || fields.is_none_or(|fields| fields.contains(*name))
                })
                .map(|(k, v)| (k.clone(), Datum::derived(v.clone(), [provenance])))
                .collect(),
            provenance,
        };
        if let Some(expr) = &p.using {
            let allowed = self.evaluate(expr, &row, &[])?;
            row.provenance = row.provenance.union(allowed.provenance());
            self.observe_control(allowed.provenance());
            if !allowed.value().as_bool()? {
                return Ok(None);
            }
        }
        for f in t.hidden_fields.iter().chain(&p.denied_fields) {
            row.fields.remove(f);
        }
        for (f, paths) in &p.denied_paths {
            if let Some(d) = row.fields.get_mut(f) {
                if let Value::Json(v) = d.value() {
                    let mut v = v.clone();
                    for path in paths {
                        remove_json_path(&mut v, path)?;
                    }
                    *d = Datum::derived(Value::Json(v), [provenance]);
                } else {
                    return Err(Error::Denied);
                }
            }
        }
        if let Some(fields) = fields {
            row.fields.retain(|name, _| fields.contains(name));
        }
        Ok(Some(row))
    }
    /// Visits the canonical snapshot without materializing a table. Bounds are complete
    /// primary keys; projection follows policy evaluation and field authorization.
    /// Returning false stops after the current authorized row. Scans retain a table fence.
    /// Policy uses this call's snapshot; epoch checks bracket traversal and run in bounded
    /// intervals. Callers must discard partial output if traversal returns an error.
    pub fn visit_rows(
        &mut self,
        table: &str,
        fields: Option<&BTreeSet<String>>,
        lower: Option<(&Key, bool)>,
        upper: Option<(&Key, bool)>,
        mut visit: impl FnMut(&mut Self, LabeledRow) -> Result<bool>,
    ) -> Result<Provenance> {
        self.visit_record_refs(table, fields, lower, upper, |tx, t, record, policy| {
            if materialized_row_bytes(&record.row) > tx.limits().transaction_bytes {
                return Err(Error::ResourceLimit("scan row memory".into()));
            }
            match tx.authorized_projected(t, record, policy, fields)? {
                Some(row) => {
                    let provenance = row.provenance;
                    Ok((visit(tx, row)?, provenance))
                }
                None => Ok((true, t.storage.provenance())),
            }
        })
    }
    /// Visits authorized columns in the requested order using one reusable value buffer.
    /// Policies and JSON masking retain the ordinary row path. No raw stored row escapes.
    /// Partial results must be discarded on error, as with `visit_rows`.
    pub fn visit_values(
        &mut self,
        table: &str,
        fields: &[String],
        lower: Option<(&Key, bool)>,
        upper: Option<(&Key, bool)>,
        mut visit: impl FnMut(&mut Self, &[Datum], Provenance) -> Result<bool>,
    ) -> Result<Provenance> {
        let provenance = self.table(table)?.storage.provenance();
        let result = (|| {
            let plan_bytes = fields.iter().fold(0usize, |n, field| {
                n.saturating_add(field.len())
                    .saturating_add(128 + std::mem::size_of::<Datum>())
            });
            if plan_bytes > self.limits().transaction_bytes {
                return Err(Error::ResourceLimit("projection memory".into()));
            }
            let projected = fields.iter().cloned().collect::<BTreeSet<_>>();
            let mut values = Vec::with_capacity(fields.len());
            let mut scalar_projection = None;
            self.visit_record_refs(
                table,
                Some(&projected),
                lower,
                upper,
                |tx, t, record, policy| {
                    values.clear();
                    let mut bytes = plan_bytes;
                    let scalar = *scalar_projection.get_or_insert_with(|| {
                        fields.iter().all(|field| {
                            t.columns.iter().any(|column| {
                                &column.name == field
                                    && matches!(
                                        column.data_type,
                                        DataType::Int
                                            | DataType::Decimal { .. }
                                            | DataType::Float
                                            | DataType::Bool
                                            | DataType::Text
                                            | DataType::Bytes
                                            | DataType::Uuid
                                            | DataType::Timestamp
                                    )
                            })
                        })
                    });
                    let row_provenance =
                        if scalar && policy.using.is_none() && policy.denied_paths.is_empty() {
                            for field in fields {
                                let value = record.row.get(field).ok_or_else(|| {
                                    Error::Validation("unknown or denied field".into())
                                })?;
                                bytes = bytes.saturating_add(crate::model::estimate_value(value));
                                if bytes > tx.limits().transaction_bytes {
                                    return Err(Error::ResourceLimit("projection memory".into()));
                                }
                                values.push(Datum::derived(value.clone(), [provenance]));
                            }
                            provenance
                        } else {
                            let row_bytes = materialized_row_bytes(&record.row);
                            if row_bytes.saturating_add(plan_bytes) > tx.limits().transaction_bytes
                            {
                                return Err(Error::ResourceLimit("scan row memory".into()));
                            }
                            let Some(row) =
                                tx.authorized_projected(t, record, policy, Some(&projected))?
                            else {
                                return Ok((true, provenance));
                            };
                            for field in fields {
                                let value = row.fields.get(field).ok_or_else(|| {
                                    Error::Validation("unknown or denied field".into())
                                })?;
                                bytes = bytes
                                    .saturating_add(crate::model::estimate_value(value.value()));
                                if row_bytes.saturating_add(bytes) > tx.limits().transaction_bytes {
                                    return Err(Error::ResourceLimit("projection memory".into()));
                                }
                                values.push(value.clone());
                            }
                            row.provenance
                        };
                    Ok((visit(tx, &values, row_provenance)?, row_provenance))
                },
            )
        })();
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }
    fn visit_record_refs(
        &mut self,
        table: &str,
        fields: Option<&BTreeSet<String>>,
        lower: Option<(&Key, bool)>,
        upper: Option<(&Key, bool)>,
        mut visit: impl FnMut(
            &mut Self,
            &Table,
            &StoredRow,
            &AccessPolicy,
        ) -> Result<(bool, Provenance)>,
    ) -> Result<Provenance> {
        use std::ops::Bound;
        let t = self.table(table)?;
        let mut provenance = t.storage.provenance();
        let result = (|| {
            self.charge(1)?;
            let policy = self.policy(table, false)?;
            for field in fields.into_iter().flatten() {
                self.check_field(table, field)?;
            }
            if lower.is_some() || upper.is_some() {
                for field in &t.primary_key {
                    self.check_field(table, field)?;
                }
            }
            let prefix = record_key(&t, &self.session.tenant, &vec![])?;
            let bound = |key: &Key| {
                if key.len() != t.primary_key.len() {
                    return Err(Error::Validation("primary key arity".into()));
                }
                record_key(&t, &self.session.tenant, key)
            };
            let lo = match lower {
                Some((key, true)) => Bound::Included(bound(key)?),
                Some((key, false)) => Bound::Excluded(bound(key)?),
                None => Bound::Included(prefix.clone()),
            };
            let hi = match upper {
                Some((key, true)) => Bound::Included(bound(key)?),
                Some((key, false)) => Bound::Excluded(bound(key)?),
                None => Bound::Excluded(format!("{prefix}g").into()),
            };
            let footprint = self.read_range(table, lo.clone(), hi.clone());
            fn value(b: &Bound<Identity>) -> &Identity {
                match b {
                    Bound::Included(v) | Bound::Excluded(v) => v,
                    Bound::Unbounded => unreachable!(),
                }
            }
            if value(&lo) > value(&hi)
                || (value(&lo) == value(&hi)
                    && (!matches!(lo, Bound::Included(_)) || !matches!(hi, Bound::Included(_))))
            {
                return Ok(provenance.union(self.control));
            }
            let records = self.working.records.clone();
            for (n, entry) in records.range((lo, hi)).enumerate() {
                let (identity, record) = entry?;
                self.charge(1)?;
                if n.is_multiple_of(1024) {
                    self.check_epoch()?;
                }
                if n >= self.limits().rows {
                    return Err(Error::ResourceLimit("scan rows".into()));
                }
                if record.tenant != self.session.tenant {
                    continue;
                }
                let (keep_going, row_provenance) = visit(self, &t, &record, &policy)?;
                provenance = provenance.union(row_provenance).union(self.control);
                if !keep_going {
                    // Stopped early: only records up to this one were read.
                    self.read_range_ended(footprint, identity);
                    break;
                }
            }
            self.check_epoch()?;
            Ok(provenance.union(self.control))
        })();
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }
    fn read_record(&mut self, table: &str, key: &Identity) {
        if self.read_tables.contains(table) {
            return;
        }
        if !self.read_records.contains(key) {
            let bytes = self
                .read_record_bytes
                .saturating_add(key.len())
                .saturating_add(128);
            if bytes.saturating_add(self.bytes) > self.limits().transaction_bytes {
                // Promote to the existing conservative fence instead of growing the set.
                self.read_tables.insert(table.into());
                return;
            }
            self.read_records.insert(key.clone());
            self.read_record_bytes = bytes;
        }
    }
    /// Whether a read of `table` is checked at commit, as a table fence or a key range.
    #[cfg(test)]
    fn fences(&self, table: &str) -> bool {
        self.read_tables.contains(table) || self.read_ranges.iter().any(|(t, _, _)| t == table)
    }
    /// Records a read of the records of `table` with identities between the bounds. Past the
    /// footprint budget it widens to a fence on the whole table, as a record read does.
    /// Returns the footprint's index while it is kept, so a read that stops early can narrow it.
    fn read_range(
        &mut self,
        table: &str,
        low: std::ops::Bound<Identity>,
        high: std::ops::Bound<Identity>,
    ) -> Option<usize> {
        use std::ops::Bound;
        if self.read_tables.contains(table) {
            return None;
        }
        let size = |b: &Bound<Identity>| match b {
            Bound::Included(k) | Bound::Excluded(k) => k.len(),
            Bound::Unbounded => 0,
        };
        let bytes = self
            .read_record_bytes
            .saturating_add(size(&low))
            .saturating_add(size(&high))
            .saturating_add(table.len())
            .saturating_add(128);
        if bytes.saturating_add(self.bytes) > self.limits().transaction_bytes {
            self.read_tables.insert(table.into());
            return None;
        }
        self.read_ranges.push((table.into(), low, high));
        self.read_record_bytes = bytes;
        Some(self.read_ranges.len() - 1)
    }
    /// Narrows a kept range footprint to end at `last`, the last record a read reached.
    fn read_range_ended(&mut self, footprint: Option<usize>, last: Identity) {
        if let Some(index) = footprint {
            self.read_ranges[index].2 = std::ops::Bound::Included(last);
        }
    }
    fn reads_conflict(&self, state: &State) -> Result<bool> {
        if self.read_tables.iter().any(|table| {
            state.table_versions.get(table).copied().unwrap_or(0) > self.snapshot.sequence
        }) {
            return Ok(true);
        }
        // A range read stands while no record in the range was written after the snapshot.
        // A catalog change may alter what the range means, so it conflicts.
        if !self.read_ranges.is_empty()
            && (state.catalog_epoch != self.snapshot.catalog_epoch
                || self.read_ranges.iter().any(|(table, low, high)| {
                    !self.read_tables.contains(table)
                        && state
                            .recent_writes
                            .written_since(self.snapshot.sequence, (low.clone(), high.clone()))
                }))
        {
            return Ok(true);
        }
        let version = |state: &State, key: &Identity| -> Result<_> {
            Ok(state.records.get(key)?.map(|r| (r.version, r.revision)))
        };
        for key in &self.read_records {
            if version(state, key)? != version(&self.snapshot, key)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// Rows of `table` held for this session's tenant, visible or not. A planning estimate:
    /// it is not an authorized read and creates no conflict fence.
    pub fn estimated_rows(&self, table: &str) -> u64 {
        self.working
            .totals
            .rows
            .get(table)
            .and_then(|tenants| tenants.get(self.session.tenant.as_str()))
            .copied()
            .unwrap_or(0)
    }
    pub fn scan(&mut self, table: &str) -> Result<Relation> {
        let p = self.table(table)?.storage.provenance();
        let r = self.scan_inner(table);
        if r.is_err() {
            self.observe_control(p);
        }
        r
    }
    fn scan_inner(&mut self, table: &str) -> Result<Relation> {
        self.charge(1)?;
        let t = self.table(table)?;
        self.policy(table, false)?;
        let prefix = record_key(&t, &self.session.tenant, &vec![])?;
        // The tenant's records of the table: writes by other tenants do not conflict.
        self.read_range(
            table,
            std::ops::Bound::Included(prefix.clone()),
            std::ops::Bound::Excluded(format!("{prefix}g").into()),
        );
        let records = self
            .working
            .records
            .range(prefix.clone()..Identity::from(format!("{prefix}g")))
            .map(|entry| entry.map(|(_, r)| r))
            .collect::<Result<Vec<_>>>()?;
        if records.len() > self.database.limits.rows {
            return Err(Error::ResourceLimit("scan rows".into()));
        }
        let mut rows = Vec::new();
        let mut bytes = records
            .capacity()
            .saturating_mul(std::mem::size_of::<Arc<StoredRow>>());
        let mut provenance = t.storage.provenance();
        for r in records {
            self.charge(1)?;
            bytes = bytes.saturating_add(materialized_row_bytes(&r.row));
            if bytes > self.database.limits.transaction_bytes {
                return Err(Error::ResourceLimit("scan memory".into()));
            }
            if let Some(row) = self.authorized(&t, &r, false)? {
                provenance = provenance.union(row.provenance);
                rows.push(row);
            }
        }
        Ok(Relation {
            rows,
            provenance: provenance.union(self.control),
        })
    }
    pub fn get(&mut self, table: &str, key: &Key) -> Result<Option<LabeledRow>> {
        Ok(self.get_versioned(table, key)?.map(|v| v.row))
    }
    /// Point relation with absence labels, field authority and ordinary conflict tracking.
    pub fn lookup_primary(&mut self, table: &str, key: &Key) -> Result<Relation> {
        let t = self.table(table)?;
        let provenance = t.storage.provenance().union(self.control);
        let result = (|| {
            for column in &t.primary_key {
                self.check_field(table, column)?;
            }
            if key.len() != t.primary_key.len() {
                return Err(Error::Validation("primary key arity".into()));
            }
            let rows: Vec<_> = self.get(table, key)?.into_iter().collect();
            if rows.iter().any(|row| {
                crate::model::estimate_row(&row.values()) > self.database.limits.transaction_bytes
            }) || rows.len() > self.database.limits.rows
            {
                return Err(Error::ResourceLimit("primary lookup memory/rows".into()));
            }
            Ok(Relation {
                provenance: rows.iter().fold(provenance.union(self.control), |p, row| {
                    p.union(row.provenance)
                }),
                rows,
            })
        })();
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }
    /// `lookup_primary` for several keys: the table, its key fields and the policy are
    /// resolved once, then every key is read, fenced and authorized as a point read is.
    /// Rows come back in the order of `keys`; an absent or hidden key adds none. `fields`
    /// names the columns the caller reads; others are left out unless a row policy or a
    /// denied path needs the whole row.
    pub fn lookup_primary_any(
        &mut self,
        table: &str,
        keys: &[Key],
        fields: Option<&BTreeSet<String>>,
    ) -> Result<Relation> {
        let t = self.table(table)?;
        let provenance = t.storage.provenance().union(self.control);
        let result = (|| {
            for column in &t.primary_key {
                self.check_field(table, column)?;
            }
            self.policy(table, false)?;
            let mut relation = Relation {
                rows: Vec::new(),
                provenance: provenance.union(self.control),
            };
            for key in keys {
                self.charge(1)?;
                if key.len() != t.primary_key.len() {
                    return Err(Error::Validation("primary key arity".into()));
                }
                let k = record_key(&t, &self.session.tenant, key)?;
                self.read_record(table, &k);
                let Some(stored) = self.working.records.get(&k)? else {
                    continue;
                };
                let policy = self.row_policy(&t.name, false)?;
                let Some(row) = self.authorized_projected(&t, &stored, &policy, fields)? else {
                    continue;
                };
                let bytes = row.fields.iter().fold(0usize, |n, (name, datum)| {
                    n.saturating_add(name.len())
                        .saturating_add(crate::model::estimate_value(datum.value()))
                });
                if bytes > self.database.limits.transaction_bytes
                    || relation.rows.len() >= self.database.limits.rows
                {
                    return Err(Error::ResourceLimit("primary lookup memory/rows".into()));
                }
                relation.provenance = relation.provenance.union(row.provenance);
                relation.rows.push(row);
            }
            Ok(relation)
        })();
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }
    pub fn get_versioned(&mut self, table: &str, key: &Key) -> Result<Option<VersionedRow>> {
        self.charge(1)?;
        let t = self.table(table)?;
        self.policy(table, false)?;
        let k = record_key(&t, &self.session.tenant, key)?;
        self.read_record(table, &k);
        if let Some(r) = self.working.records.get(&k)? {
            Ok(self.authorized(&t, &r, false)?.map(|row| VersionedRow {
                row,
                version: VersionToken {
                    incarnation: self.database.incarnation,
                    sequence: r.version,
                    revision: r.revision,
                },
            }))
        } else {
            Ok(None)
        }
    }
    pub fn exists(&mut self, table: &str, key: &Key) -> Result<Datum> {
        let p = self.table(table)?.storage.provenance();
        Ok(Datum::derived(
            Value::Bool(self.get(table, key)?.is_some()),
            [p.union(self.control)],
        ))
    }
    pub fn range(
        &mut self,
        table: &str,
        start: Option<&Key>,
        end: Option<&Key>,
        limit: usize,
    ) -> Result<Relation> {
        let provenance = self.table(table)?.storage.provenance();
        let result = (|| {
            self.charge(1)?;
            let t = self.table(table)?;
            for field in &t.primary_key {
                self.check_field(table, field)?;
            }
            self.policy(table, false)?;
            let prefix = record_key(&t, &self.session.tenant, &vec![])?;
            let lower = start
                .map(|key| record_key(&t, &self.session.tenant, key))
                .transpose()?
                .unwrap_or_else(|| prefix.clone());
            // The canonical key encoding is prefix-free; 'g' follows every hex digit.
            let upper = end
                .map(|key| record_key(&t, &self.session.tenant, key))
                .transpose()?
                .unwrap_or_else(|| format!("{prefix}g").into());
            let footprint = self.read_range(
                table,
                std::ops::Bound::Included(lower.clone()),
                std::ops::Bound::Excluded(upper.clone()),
            );
            let mut relation = Relation {
                rows: Vec::new(),
                provenance,
            };
            if lower < upper && limit > 0 {
                let records = self.working.records.clone();
                let mut bytes = 0usize;
                for (visited, entry) in records.range(lower..upper).enumerate() {
                    let (identity, record) = entry?;
                    self.charge(1)?;
                    if visited >= self.database.limits.rows {
                        return Err(Error::ResourceLimit("range rows".into()));
                    }
                    bytes = bytes.saturating_add(materialized_row_bytes(&record.row));
                    if bytes > self.database.limits.transaction_bytes {
                        return Err(Error::ResourceLimit("range memory".into()));
                    }
                    if let Some(row) = self.authorized(&t, &record, false)? {
                        relation.provenance = relation.provenance.union(row.provenance);
                        relation.rows.push(row);
                        if relation.rows.len() == limit {
                            // Only records up to this one were read.
                            self.read_range_ended(footprint, identity);
                            break;
                        }
                    }
                }
            }
            relation.provenance = relation.provenance.union(self.control);
            Ok(relation)
        })();
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }
    pub fn put(&mut self, table: &str, row: Row) -> Result<()> {
        self.put_labeled(table, LabeledRow::input(row))
    }
    pub fn insert(&mut self, table: &str, row: Row) -> Result<()> {
        self.insert_labeled(table, LabeledRow::input(row))
    }
    pub fn put_labeled(&mut self, table: &str, row: LabeledRow) -> Result<()> {
        self.statement(|tx| {
            tx.check_write_targets(table, row.fields.keys())?;
            tx.mutate_inner(table, row, false)
        })
    }
    pub fn insert_labeled(&mut self, table: &str, row: LabeledRow) -> Result<()> {
        self.statement(|tx| {
            tx.check_write_targets(table, row.fields.keys())?;
            tx.mutate_inner(table, row, true)
        })
    }
    pub fn patch_labeled(&mut self, table: &str, key: &Key, changes: LabeledRow) -> Result<()> {
        self.statement(|tx| {
            let t = tx.table(table)?;
            tx.policy(table, true)?;
            tx.check_write_targets(table, changes.fields.keys())?;
            let k = record_key(&t, &tx.session.tenant, key)?;
            tx.read_record(table, &k);
            let old = tx.working.records.get(&k)?.ok_or(Error::NotFound)?;
            if !tx.writable(&t, &old)? {
                return Err(Error::NotFound);
            }
            let mut merged = LabeledRow::input(old.row.as_ref().clone());
            merged.provenance = changes.provenance;
            for (k, v) in changes.fields {
                merged.fields.insert(k, v);
            }
            if t.key(&merged.values())? != *key {
                return Err(Error::Unsupported(
                    "primary-key updates; delete and insert explicitly".into(),
                ));
            }
            tx.mutate_inner(table, merged, false)
        })
    }
    fn check_write_targets<'a>(
        &self,
        table: &str,
        fields: impl IntoIterator<Item = &'a String>,
    ) -> Result<()> {
        let t = self.table(table)?;
        let p = self.policy(table, true)?;
        for f in fields {
            if t.hidden_fields.contains(f)
                || p.denied_fields.contains(f)
                || p.denied_paths.contains_key(f)
            {
                return Err(Error::Denied);
            }
        }
        Ok(())
    }
    pub fn patch_json(
        &mut self,
        table: &str,
        key: &Key,
        field: &str,
        path: &str,
        replacement: Option<Datum>,
    ) -> Result<()> {
        self.statement(|tx| {
            let t = tx.table(table)?;
            let policy = tx.policy(table, true)?;
            if t.hidden_fields.contains(field) || policy.denied_fields.contains(field) {
                return Err(Error::Denied);
            }
            let parts = crate::json::compile_path(path)?;
            for denied in policy.denied_paths.get(field).into_iter().flatten() {
                let denied = crate::json::compile_path(denied)?;
                if parts.starts_with(&denied) || denied.starts_with(&parts) {
                    return Err(Error::Denied);
                }
                if replacement.is_none()
                    && let Some(crate::json::PathPart::Index(index)) = parts.last()
                {
                    let parent = &parts[..parts.len() - 1];
                    if denied.starts_with(parent)
                        && let Some(crate::json::PathPart::Index(protected)) =
                            denied.get(parent.len())
                        && index <= protected
                    {
                        return Err(Error::Denied);
                    }
                }
            }
            let k = record_key(&t, &tx.session.tenant, key)?;
            tx.read_record(table, &k);
            let old = tx.working.records.get(&k)?.ok_or(Error::NotFound)?;
            if !tx.writable(&t, &old)? {
                return Err(Error::NotFound);
            }
            let Some(Value::Json(value)) = old.row.get(field) else {
                return Err(Error::Validation("JSON column required".into()));
            };
            let mut value = value.clone();
            let provenance = replacement
                .as_ref()
                .map_or(Provenance::Durable, Datum::provenance)
                .union(t.storage.provenance());
            let replacement = replacement
                .map(|d| {
                    if let Value::Json(v) = d.value() {
                        Ok(v.clone())
                    } else {
                        Err(Error::Validation("JSON patch value required".into()))
                    }
                })
                .transpose()?;
            set_json_path(&mut value, &parts, replacement)?;
            let mut row = LabeledRow::input(old.row.as_ref().clone());
            row.fields.insert(
                field.into(),
                Datum::derived(Value::Json(value), [provenance]),
            );
            tx.mutate_inner(table, row, false)
        })
    }
    fn mutate_inner(&mut self, table: &str, mut row: LabeledRow, insert_only: bool) -> Result<()> {
        self.charge(1)?;
        let t = self.table(table)?;
        let policy = self.policy(table, true)?;
        t.assign(&mut row)?;
        self.durable_effect(row.provenance(), t.storage)?;
        let mut values = row.values();
        if let Some(v) = values.get("tenant_id")
            && v != &Value::Text(self.session.tenant.clone())
        {
            return Err(Error::Denied);
        }
        let key = t.key(&values)?;
        let k = record_key(&t, &self.session.tenant, &key)?;
        self.read_record(table, &k);
        let old = self.working.records.get(&k)?;
        if insert_only && old.is_some() {
            return Err(Error::Constraint);
        }
        if let Some(old) = &old
            && !self.writable(&t, old)?
        {
            return Err(Error::Denied);
        }
        if policy
            .denied_fields
            .iter()
            .chain(&t.hidden_fields)
            .any(|f| old.as_ref().and_then(|r| r.row.get(f)) != values.get(f))
        {
            return Err(Error::Denied);
        }
        for (f, paths) in &policy.denied_paths {
            for path in paths {
                let a = old.as_ref().and_then(|r| r.row.get(f));
                let b = values.get(f);
                let at = |v: Option<&Value>| -> Result<Option<serde_json::Value>> {
                    if let Some(Value::Json(v)) = v {
                        Ok(crate::json_path(v, path)?.cloned())
                    } else {
                        Ok(None)
                    }
                };
                if at(a)? != at(b)? {
                    return Err(Error::Denied);
                }
            }
        }
        let event = if old.is_some() {
            TriggerEvent::Update
        } else {
            TriggerEvent::Insert
        };
        self.prepare_files(&t, &mut row, old.as_deref())?;
        self.fire_triggers(
            table,
            event,
            TriggerTiming::Before,
            old.as_ref().map(|r| r.row.as_ref().clone()),
            &mut row,
        )?;
        // A BEFORE trigger may have assigned to the row as well.
        t.assign(&mut row)?;
        self.durable_effect(row.provenance(), t.storage)?;
        self.prepare_files(&t, &mut row, old.as_deref())?;
        values = row.values();
        if t.key(&values)? != key {
            return Err(Error::Unsupported(
                "primary-key updates; delete and insert explicitly".into(),
            ));
        }
        t.validate(&values)?;
        if let Some(tenant) = values.get("tenant_id")
            && tenant != &Value::Text(self.session.tenant.clone())
        {
            return Err(Error::Denied);
        }
        if policy
            .denied_fields
            .iter()
            .chain(&t.hidden_fields)
            .any(|f| old.as_ref().and_then(|r| r.row.get(f)) != values.get(f))
        {
            return Err(Error::Denied);
        }
        check_hidden_paths(&policy, old.as_ref().map(|r| r.row.as_ref()), &values)?;
        self.mutation_policy(&t, old.as_deref(), Some(&row))?;
        for check in &t.checks {
            let v = self.evaluate(check, &row, &[])?;
            self.observe_control(v.provenance());
            if v.value() != &Value::Null && !v.value().as_bool()? {
                return Err(Error::Constraint);
            }
        }
        self.durable_effect(row.provenance(), t.storage)?;
        let tenant = self.session.tenant.clone();
        let derived = self.derive_written(&t, &tenant, &values)?;
        let r = StoredRow {
            table: table.into(),
            tenant: self.session.tenant.clone(),
            key,
            row: values.into(),
            version: self.snapshot.sequence + 1,
            revision: random_id()?,
            derived,
            expires_unix_ms: old.as_ref().and_then(|r| r.expires_unix_ms),
        };
        self.bytes = self
            .bytes
            .checked_add(encode(&r)?.len())
            .ok_or_else(|| Error::ResourceLimit("transaction bytes".into()))?;
        if self.bytes.saturating_add(self.read_record_bytes)
            > self.database.limits.transaction_bytes
        {
            return Err(Error::ResourceLimit("transaction bytes".into()));
        }
        let candidate = Arc::new(r);
        replace_record(&mut self.working, k.clone(), Some(candidate.clone()))?;
        self.writes.insert(k);
        self.write_tables.insert(table.into());
        if !self.validate_insert_constraints(&t, &candidate, old.as_deref())? {
            self.validate_constraints_for(table)?;
        }
        if let Some(old) = &old {
            self.restrict_referenced_key_update(&t, old, &candidate)?;
        }
        self.refresh_related(&t, old.as_deref(), Some(&candidate))?;
        self.fire_triggers(
            table,
            event,
            TriggerTiming::After,
            old.map(|r| r.row.as_ref().clone()),
            &mut row,
        )?;
        self.durable_effect(row.provenance(), t.storage)?;
        Ok(())
    }
    pub fn delete(&mut self, table: &str, key: &Key) -> Result<bool> {
        self.delete_labeled(table, key, Provenance::Durable)
    }
    pub fn delete_labeled(&mut self, table: &str, key: &Key, p: Provenance) -> Result<bool> {
        self.statement(|tx| {
            // Referential actions leave dangling references until every affected row is
            // handled, so the whole delete is validated once, after the last action.
            let outer = !std::mem::replace(&mut tx.deferred_constraints, true);
            // Cascaded deletes are queued, not recursed into, so a long reference chain costs
            // heap and work budget, never stack depth.
            let mut pending = Vec::new();
            let mut deleted = tx.delete_row(table, key, p, false, &mut pending);
            while deleted.is_ok()
                && let Some((child, key)) = pending.pop()
            {
                if let Err(error) = tx.delete_row(&child, &key, p, true, &mut pending) {
                    deleted = Err(error);
                }
            }
            if outer {
                tx.deferred_constraints = false;
            }
            let deleted = deleted?;
            let has_dependents = tx.working.tables.values().any(|child| {
                child.foreign_keys.iter().any(|fk| fk.parent_table == table)
                    || child
                        .edge
                        .as_ref()
                        .is_some_and(|edge| edge.from_table == table || edge.to_table == table)
            });
            let has_triggers = tx
                .working
                .triggers
                .iter()
                .any(|trigger| trigger.table == table);
            if deleted && outer && (has_dependents || has_triggers) {
                tx.validate_all_constraints()?;
            }
            Ok(deleted)
        })
    }
    fn delete_row(
        &mut self,
        table: &str,
        key: &Key,
        p: Provenance,
        cascaded: bool,
        pending: &mut Vec<(String, Key)>,
    ) -> Result<bool> {
        let t = self.table(table)?;
        self.policy(table, true)?;
        self.durable_effect(p, t.storage)?;
        let k = record_key(&t, &self.session.tenant, key)?;
        self.read_record(table, &k);
        let Some(r) = self.working.records.get(&k)? else {
            return Ok(false);
        };
        if !self.writable(&t, &r)? {
            // A cascade never skips a referencing row this session may not delete.
            return if cascaded {
                Err(Error::Constraint)
            } else {
                Ok(false)
            };
        }
        self.mutation_policy(&t, Some(&r), None)?;
        let mut row = LabeledRow::input(r.row.as_ref().clone());
        self.fire_triggers(
            table,
            TriggerEvent::Delete,
            TriggerTiming::Before,
            Some(r.row.as_ref().clone()),
            &mut row,
        )?;
        replace_record(&mut self.working, k.clone(), None)?;
        self.writes.insert(k);
        self.write_tables.insert(table.into());
        self.refresh_related(&t, Some(&r), None)?;
        self.referential_actions(&t.name, &r, pending)?;
        self.fire_triggers(
            table,
            TriggerEvent::Delete,
            TriggerTiming::After,
            Some(r.row.as_ref().clone()),
            &mut row,
        )?;
        self.durable_effect(p, t.storage)?;
        Ok(true)
    }
    /// Applies `ON DELETE CASCADE` / `SET NULL` for rows referencing `deleted`. Every affected
    /// row goes through the ordinary delete or update path, so policies, triggers, provenance
    /// and conflict fences apply to it exactly as to a direct statement.
    fn referential_actions(
        &mut self,
        parent: &str,
        deleted: &StoredRow,
        pending: &mut Vec<(String, Key)>,
    ) -> Result<()> {
        let mut targets = Vec::new();
        for child in self.working.tables.values() {
            for fk in &child.foreign_keys {
                if fk.parent_table != parent || fk.on_delete == ReferentialAction::Restrict {
                    continue;
                }
                let key = fk
                    .parent_columns
                    .iter()
                    .map(|c| deleted.row.get(c).cloned().unwrap_or(Value::Null))
                    .collect::<Vec<_>>();
                if !key.contains(&Value::Null) {
                    targets.push((child.name.clone(), fk.columns.clone(), key, fk.on_delete));
                }
            }
            if let Some(edge) = &child.edge
                && edge.on_delete == ReferentialAction::Cascade
            {
                for (name, columns) in [
                    (&edge.from_table, &edge.from_columns),
                    (&edge.to_table, &edge.to_columns),
                ] {
                    if name == parent {
                        targets.push((
                            child.name.clone(),
                            columns.clone(),
                            deleted.key.clone(),
                            ReferentialAction::Cascade,
                        ));
                    }
                }
            }
        }
        for (child, columns, key, action) in targets {
            let t = self.table(&child)?;
            self.read_tables.insert(child.clone());
            // ponytail: scans the referencing collection's tenant range per deleted row;
            // use an ordered index or adjacency lookup if cascades get hot.
            let prefix = record_key(&t, &deleted.tenant, &vec![])?;
            let rows = self
                .working
                .records
                .range(prefix.clone()..Identity::from(format!("{prefix}g")))
                .map(|entry| entry.map(|(_, r)| r))
                .collect::<Result<Vec<_>>>()?;
            for candidate in rows {
                self.charge(1)?;
                if !columns
                    .iter()
                    .map(|c| candidate.row.get(c))
                    .eq(key.iter().map(Some))
                {
                    continue;
                }
                // An earlier action in this delete may already have removed or changed it.
                let k = record_key(&t, &candidate.tenant, &candidate.key)?;
                let Some(current) = self.working.records.get(&k)? else {
                    continue;
                };
                if action == ReferentialAction::Cascade {
                    pending.push((child.clone(), current.key.clone()));
                } else {
                    let mut next = current.row.as_ref().clone();
                    for c in &columns {
                        next.insert(c.clone(), Value::Null);
                    }
                    self.mutate_inner(&child, LabeledRow::input(next), false)?;
                }
            }
        }
        Ok(())
    }
    pub fn compare_and_set(
        &mut self,
        table: &str,
        key: &Key,
        expected: Option<&VersionToken>,
        row: Row,
    ) -> Result<bool> {
        self.statement(|tx| {
            tx.check_write_targets(table, row.keys())?;
            let current = tx.get_versioned(table, key)?;
            if current.as_ref().map(|r| &r.version) != expected {
                return Ok(false);
            }
            let t = tx.table(table)?;
            if t.key(&row)? != *key {
                return Err(Error::Validation("CAS key differs from row".into()));
            }
            tx.mutate_inner(table, LabeledRow::input(row), false)?;
            Ok(true)
        })
    }
    fn validate_insert_constraints(
        &mut self,
        table: &Table,
        row: &StoredRow,
        previous: Option<&StoredRow>,
    ) -> Result<bool> {
        if self.deferred_constraints {
            return Ok(true);
        }
        // Schema edits in this transaction leave alternate-key entries to the commit rebuild.
        if self.metadata {
            return Ok(false);
        }
        let parents = table
            .foreign_keys
            .iter()
            .map(|foreign| self.table(&foreign.parent_table))
            .collect::<Result<Vec<_>>>()?;
        if table
            .foreign_keys
            .iter()
            .zip(&parents)
            .any(|(foreign, parent)| {
                foreign.parent_columns != parent.primary_key
                    && !parent.unique.contains(&foreign.parent_columns)
            })
        {
            return Ok(false);
        }
        // The table held its constraints before this write, and a write keeps its primary
        // key, so only this row's changed alternate keys and references can newly fail.
        // Changed claims and references retain their conservative table fences.
        if table.edge.is_some() {
            self.read_tables.insert(table.name.clone());
        }
        let identity = record_key(table, &row.tenant, &row.key)?;
        for columns in &table.unique {
            self.charge(1)?;
            let entry = unique_entry(columns, &row.row)?;
            // An unchanged claim was valid before this write. Its canonical row is
            // already in read_records, so a concurrent change to its owner conflicts.
            if let Some(previous) = previous
                && unique_entry(columns, &previous.row)? == entry
            {
                continue;
            }
            self.read_tables.insert(table.name.clone());
            let Some(entry) = entry else {
                continue;
            };
            let entry = format!("{}{entry}", access_prefix(table, &row.tenant, "unique"));
            if self
                .working
                .access
                .get(&entry)?
                .iter()
                .any(|holder| *holder != identity)
            {
                return Err(Error::Constraint);
            }
        }
        for (foreign, parent) in table.foreign_keys.iter().zip(&parents) {
            self.read_tables.insert(foreign.parent_table.clone());
            self.charge(1)?;
            let key = foreign
                .columns
                .iter()
                .map(|column| row.row.get(column).cloned().unwrap_or(Value::Null))
                .collect::<Vec<_>>();
            if key.contains(&Value::Null) {
                continue;
            }
            let found = if foreign.parent_columns == parent.primary_key {
                self.working
                    .records
                    .contains_key(&record_key(parent, &row.tenant, &key)?)?
            } else {
                let entry = format!(
                    "{}{}:{}",
                    access_prefix(parent, &row.tenant, "unique"),
                    foreign.parent_columns.join(","),
                    hex(&encode_key(&key)?)
                );
                self.working.access.contains_key(&entry)?
            };
            if !found {
                return Err(Error::Constraint);
            }
        }
        if let Some(edge) = &table.edge {
            for (parent, columns) in [
                (&edge.from_table, &edge.from_columns),
                (&edge.to_table, &edge.to_columns),
            ] {
                let parent_table = self.table(parent)?;
                if parent_table.storage != table.storage {
                    return Err(Error::Constraint);
                }
                self.read_tables.insert(parent.clone());
                self.charge(1)?;
                let key = columns
                    .iter()
                    .map(|c| row.row.get(c).cloned().ok_or(Error::Constraint))
                    .collect::<Result<Vec<_>>>()?;
                if !self.working.records.contains_key(&record_key(
                    &parent_table,
                    &row.tenant,
                    &key,
                )?)? {
                    return Err(Error::Constraint);
                }
            }
        }
        Ok(true)
    }
    /// An update may not change an alternate key that a row of another table references.
    /// The primary key cannot change, and deletes apply their own referential action.
    fn restrict_referenced_key_update(
        &mut self,
        parent: &Table,
        old: &StoredRow,
        new: &StoredRow,
    ) -> Result<()> {
        if parent.unique.is_empty() {
            return Ok(());
        }
        let value = |row: &StoredRow, columns: &[String]| -> Vec<Value> {
            columns
                .iter()
                .map(|c| row.row.get(c).cloned().unwrap_or(Value::Null))
                .collect()
        };
        let children = self
            .working
            .tables
            .values()
            .filter(|child| {
                child.foreign_keys.iter().any(|foreign| {
                    foreign.parent_table == parent.name
                        && foreign.parent_columns != parent.primary_key
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        for child in children {
            for foreign in child.foreign_keys.iter().filter(|foreign| {
                foreign.parent_table == parent.name && foreign.parent_columns != parent.primary_key
            }) {
                let before = value(old, &foreign.parent_columns);
                if before.contains(&Value::Null) || before == value(new, &foreign.parent_columns) {
                    continue;
                }
                let before = encode_key(&before)?;
                self.read_tables.insert(child.name.clone());
                // ponytail: scans the referencing table's tenant range, only when a referenced
                // alternate key actually changes; index the referencing columns if that gets hot.
                let prefix = record_key(&child, &old.tenant, &vec![])?;
                let rows = self
                    .working
                    .records
                    .range(prefix.clone()..Identity::from(format!("{prefix}g")))
                    .map(|entry| entry.map(|(_, row)| row))
                    .collect::<Result<Vec<_>>>()?;
                for row in rows {
                    self.charge(1)?;
                    let key = value(&row, &foreign.columns);
                    if !key.contains(&Value::Null) && encode_key(&key)? == before {
                        return Err(Error::Constraint);
                    }
                }
            }
        }
        Ok(())
    }
    fn validate_constraints_for(&mut self, table: &str) -> Result<()> {
        if self.deferred_constraints {
            return Ok(());
        }
        let t = self.table(table)?;
        let rows = table_rows(&self.working.records, &t).collect::<Result<Vec<_>>>()?;
        self.read_tables.insert(table.into());
        for cols in &t.unique {
            let mut seen = BTreeSet::new();
            for r in &rows {
                self.charge(1)?;
                let key = cols
                    .iter()
                    .map(|c| r.row.get(c).cloned().unwrap_or(Value::Null))
                    .collect::<Vec<_>>();
                if key.contains(&Value::Null) {
                    continue;
                }
                let enc = encode_key(&key)?;
                if !seen.insert((r.tenant.clone(), enc)) {
                    return Err(Error::Constraint);
                }
            }
        }
        for fk in &t.foreign_keys {
            self.read_tables.insert(fk.parent_table.clone());
            let mut parents = BTreeSet::new();
            let parent = self.table(&fk.parent_table)?;
            for r in table_rows(&self.working.records, &parent) {
                let r = r?;
                let key = fk
                    .parent_columns
                    .iter()
                    .map(|c| r.row.get(c).cloned().ok_or(Error::Constraint))
                    .collect::<Result<Vec<_>>>()?;
                if !key.contains(&Value::Null) {
                    parents.insert((r.tenant.clone(), encode_key(&key)?));
                }
            }
            for r in &rows {
                self.charge(1)?;
                let key = fk
                    .columns
                    .iter()
                    .map(|c| r.row.get(c).cloned().unwrap_or(Value::Null))
                    .collect::<Vec<_>>();
                if key.contains(&Value::Null) {
                    continue;
                }
                if !parents.contains(&(r.tenant.clone(), encode_key(&key)?)) {
                    return Err(Error::Constraint);
                }
            }
        }
        if let Some(e) = &t.edge {
            for (parent, columns) in [
                (&e.from_table, &e.from_columns),
                (&e.to_table, &e.to_columns),
            ] {
                let pt = self.table(parent)?;
                if pt.storage != t.storage {
                    return Err(Error::Constraint);
                }
                self.read_tables.insert(parent.clone());
                for r in &rows {
                    self.charge(1)?;
                    let key = columns
                        .iter()
                        .map(|c| r.row.get(c).cloned().ok_or(Error::Constraint))
                        .collect::<Result<Vec<_>>>()?;
                    let k = record_key(&pt, &r.tenant, &key)?;
                    if !self.working.records.contains_key(&k)? {
                        return Err(Error::Constraint);
                    }
                }
            }
        }
        Ok(())
    }
    fn require_probe(
        &self,
        authority: &AccessPolicy,
        table: &str,
        fields: &[String],
    ) -> Result<()> {
        if self.session.admin || authority.constraint_probe {
            return Ok(());
        }
        let p = self.policy(table, false)?;
        let t = self.table(table)?;
        if p.using.is_some()
            || fields.iter().any(|f| {
                p.denied_fields.contains(f)
                    || p.denied_paths.contains_key(f)
                    || t.hidden_fields.contains(f)
            })
        {
            Err(Error::Denied)
        } else {
            Ok(())
        }
    }
    fn validate_all_constraints(&mut self) -> Result<()> {
        self.check_relations()?;
        cache::expiry_compatible(&self.working)?;
        let names = self.working.tables.keys().cloned().collect::<Vec<_>>();
        for name in names {
            self.validate_constraints_for(&name)?;
        }
        Ok(())
    }
    pub fn commit(mut self, id: impl Into<String>) -> Result<CommitReceipt> {
        let file_gate = self.database.file_gate.clone();
        let _file_guard = if self.pending_files.is_empty() {
            None
        } else {
            Some(file_gate.lock().map_err(|_| Error::StorageUnavailable)?)
        };
        self.database.require_writable()?;
        self.charge(0)?;
        self.check_epoch()?;
        let id = id.into();
        if id.is_empty() || id.len() > 256 {
            return Err(Error::Validation("request ID length".into()));
        }
        let digest = if let Some(digest) = self.request_digest {
            digest
        } else {
            let mut h = Sha256::new();
            for k in &self.writes {
                if self.mode == Some(StoragePolicy::Durable)
                    && match self.working.records.get(k)? {
                        Some(r) => Some(r),
                        None => self.snapshot.records.get(k)?,
                    }
                    .is_some_and(|r| {
                        self.working
                            .tables
                            .get(&r.table)
                            .or_else(|| self.snapshot.tables.get(&r.table))
                            .is_some_and(|t| t.storage == StoragePolicy::MemoryOnly)
                    })
                {
                    continue;
                }
                h.update(k.as_bytes());
                if let Some(r) = self.working.records.get(k)? {
                    h.update(encode(&self.file_digest_row(&r.row)).unwrap_or_default());
                    if self.mode == Some(StoragePolicy::MemoryOnly) {
                        h.update(encode(&r.expires_unix_ms).unwrap_or_default());
                    }
                }
            }
            if self.metadata {
                h.update(encode(&self.working.tables).unwrap_or_default());
                h.update(encode(&self.working.schemas).unwrap_or_default());
                h.update(encode(&self.working.named_types).unwrap_or_default());
                h.update(encode(&self.working.storage_connections).unwrap_or_default());
                h.update(encode(&self.working.namespaces).unwrap_or_default());
            }
            if self.security {
                h.update(encode(&self.working.grants).unwrap_or_default());
                h.update(encode(&self.working.roles).unwrap_or_default());
                h.update(encode(&self.working.memberships).unwrap_or_default());
            }
            if self.routine_metadata {
                h.update(encode(&self.working.routines).unwrap_or_default());
                h.update(encode(&self.working.routine_sources).unwrap_or_default());
                h.update(encode(&self.working.routine_source_stale).unwrap_or_default());
                h.update(encode(&self.working.triggers).unwrap_or_default());
            }
            h.finalize().into()
        };
        let scope_id = receipt_key(&self.session, &id);
        self.validate_final_files()?;
        self.upload_files(&scope_id, digest)?;
        let database = self.database.clone();
        let (reply, outcome) = std::sync::mpsc::sync_channel(1);
        database
            .commits
            .lock()
            .map_err(|_| Error::StorageUnavailable)?
            .push_back(Pending {
                run: Box::new(move |inner| self.commit_locked(inner, id, digest, scope_id)),
                reply,
            });
        #[cfg(test)]
        drop(database.commit_gate.read());
        let inner = database.settled()?;
        // Whoever held the lock before may already have run this commit with its own.
        if let Ok(settled) = outcome.try_recv() {
            return settled;
        }
        drop(lead(&database, inner)?);
        outcome.recv().map_err(|_| Error::StorageUnavailable)?
    }

    /// Validates and applies one commit under the commit lock. Its log record is written but
    /// not yet synced: the caller reports the outcome only after the sync.
    fn commit_locked(
        mut self,
        inner: &mut Inner,
        id: String,
        digest: [u8; 32],
        scope_id: Identity,
    ) -> Result<CommitReceipt> {
        if !self.session.valid() {
            return Err(Error::Denied);
        }
        if inner.stopped {
            return Err(Error::StorageUnavailable);
        }
        cache::purge_expired(inner, cache::now_ms()?)?;
        if inner.state.security_epoch != self.snapshot.security_epoch {
            return Err(Error::Denied);
        }
        match inner.state.receipts.lookup(&scope_id, now())? {
            ReceiptLookup::New => {}
            ReceiptLookup::Expired => return Err(Error::ReceiptExpired),
            ReceiptLookup::Live(r) => {
                return if r.digest == digest {
                    Ok(r.as_ref().clone())
                } else {
                    Err(Error::RequestMismatch)
                };
            }
        }
        if (self.metadata || !self.writes.is_empty() || self.security || self.routine_metadata)
            && inner.state.catalog_epoch != self.snapshot.catalog_epoch
        {
            return Err(Error::Conflict);
        }
        if self.reads_conflict(&inner.state)? {
            return Err(Error::Conflict);
        }
        if self.security && inner.state.security_epoch != self.snapshot.security_epoch {
            return Err(Error::Conflict);
        }
        let seq = inner
            .state
            .sequence
            .checked_add(1)
            .ok_or(Error::StorageUnavailable)?;
        let durable = self.mode == Some(StoragePolicy::Durable) && inner.store.is_some();
        if self.mode == Some(StoragePolicy::Durable)
            && inner.store.is_none()
            && !self.writes.is_empty()
        {
            return Err(Error::StorageUnavailable);
        }
        let receipt = CommitReceipt {
            incarnation: self.database.incarnation,
            sequence: seq,
            request_id: id,
            digest,
            durable,
            expires_unix: now().saturating_add(self.database.limits.receipt_retention_seconds),
        };
        let mut next = (*inner.state).clone();
        next.sequence = seq;
        if self.metadata {
            next.tables = self.working.tables.clone();
            next.schemas = self.working.schemas.clone();
            next.named_types = self.working.named_types.clone();
            next.storage_connections = self.working.storage_connections.clone();
            next.object_namespace = self.working.object_namespace;
            next.namespaces = self.working.namespaces.clone();
            next.next_id = self.working.next_id;
            next.catalog_epoch += 1;
        }
        if self.security {
            next.grants = self.working.grants.clone();
            next.audit_policy = self.working.audit_policy;
            next.roles = self.working.roles.clone();
            next.memberships = self.working.memberships.clone();
            next.security_epoch += 1;
        }
        if self.routine_metadata {
            next.routines = self.working.routines.clone();
            next.routine_sources = self.working.routine_sources.clone();
            next.routine_source_stale = self.working.routine_source_stale.clone();
            next.triggers = self.working.triggers.clone();
            next.catalog_epoch += 1;
        }
        let mut writes = Vec::new();
        // Records written and the index entries they left or joined, for range readers.
        let mut changed = Vec::new();
        for k in &self.writes {
            let r = self.working.records.get(k)?.map(|r| {
                if r.version == seq {
                    r.clone()
                } else {
                    let mut r = (*r).clone();
                    r.version = seq;
                    Arc::new(r)
                }
            });
            let old = if self.metadata {
                // Canonical access roots are rebuilt below before any publication.
                if let Some(row) = &r {
                    next.records.insert(k.clone(), row.clone())?
                } else {
                    next.records.remove(k)?
                }
            } else {
                replace_record_returning(&mut next, k.clone(), r.clone())?
            };
            changed.push(k.clone());
            for row in old.iter().chain(&r) {
                changed_entries(&next, row, &mut changed);
            }
            writes.push((k.clone(), r));
        }
        next.recent_writes.record(seq, changed);
        for t in &self.write_tables {
            next.table_versions.insert(t.clone(), seq);
        }
        let audited = self.audit_operation.is_some()
            || self.security
            || self.metadata
            || self.routine_metadata
            || next.audit_policy == AuditPolicy::AllCommits;
        let audit: Vec<_> = audited
            .then(|| AuditEvent {
                principal: self.session.principal.clone(),
                tenant: self.session.tenant.clone(),
                operation: if let Some(operation) = &self.audit_operation {
                    operation.as_str()
                } else if self.security {
                    "policy"
                } else if self.metadata {
                    "catalog"
                } else if self.routine_metadata {
                    "routine"
                } else {
                    "commit"
                }
                .into(),
                sequence: seq,
                success: self.audit_success,
                timestamp_unix: now(),
                detail: None,
            })
            .into_iter()
            .collect();
        next.receipts
            .insert(scope_id.clone(), Arc::new(receipt.clone()));
        // Expired memory-only receipts leave memory when the earliest falls due; durable ones
        // go to a run at the next checkpoint and expire there. Readers already treat a
        // receipt past its expiry as expired.
        let receipt_prune_at = if now() >= inner.receipt_prune_at {
            next.receipts.prune_volatile(now())
        } else if receipt.durable {
            inner.receipt_prune_at
        } else {
            inner.receipt_prune_at.min(receipt.expires_unix)
        };
        if self.metadata {
            // Metadata commits bypass `replace_record` above; totals follow the final records.
            next.totals = build_totals(&next)?;
        }
        if self.metadata {
            // Schema changes can replace table identities and every row's derived entries.
            // The consumed transaction no longer needs its intermediate index roots.
            self.savepoints.clear();
            self.working.records = Records::new();
            self.writes.clear();
            self.working.access = Access::new();
            self.working.text_stats = TextStats::new();
            next.access = build_access(&next)?;
            next.text_stats = build_text_stats(&next)?;
        }
        // Counted after a schema change rebuilt the derived entries.
        if memory_bytes(&next) > self.database.limits.budget().admission {
            next.totals.shed_impacts();
        }
        if memory_bytes(&next) > self.database.limits.budget().admission {
            return Err(Error::ResourceLimit("instance memory".into()));
        }
        let next = Arc::new(next);
        if self.metadata || self.routine_metadata {
            cache::expiry_compatible(&next)?;
        } else {
            // Without a schema or trigger edit, only this commit's rows can break the rule.
            cache::expiry_compatible_rows(&next, self.writes.iter())?;
        }
        // Every record read this commit needs happens before the audit record and the log
        // write, so a failed read is a plain failure, never an unknown outcome.
        let next_expiry = cache::next_expiry(&next)?;
        if durable {
            let mut kept = Vec::with_capacity(writes.len());
            for (k, r) in writes {
                let stored = match &r {
                    Some(r) => Some(r.clone()),
                    None => self.snapshot.records.get(&k)?,
                };
                if stored.is_some_and(|r| {
                    next.tables
                        .get(&r.table)
                        .or_else(|| self.snapshot.tables.get(&r.table))
                        .is_some_and(|t| t.storage == StoragePolicy::Durable)
                }) {
                    kept.push((k, r));
                }
            }
            writes = kept;
        }
        // Written ahead of the log record and synced with it (`lead`). A write that may have
        // reached the file stops writes; one refused before any byte is a plain failure.
        if let Err(error) = inner.audit.append(&audit, &self.database.limits, now()) {
            if inner.audit.is_poisoned() {
                inner.stopped = true;
            }
            return Err(error);
        }
        let mut checkpointed = false;
        let mut appended = 0;
        if durable {
            let batch = PersistentBatch {
                version: object_storage::format_version(&next),
                sequence: seq,
                tables: self.metadata.then(|| next.tables.as_ref().clone()),
                namespaces: self.metadata.then(|| next.namespaces.as_ref().clone()),
                schemas: self.metadata.then(|| next.schemas.as_ref().clone()),
                named_types: self.metadata.then(|| next.named_types.as_ref().clone()),
                storage_connections: self
                    .metadata
                    .then(|| next.storage_connections.as_ref().clone()),
                object_namespace: next.object_namespace,
                grants: self.security.then(|| next.grants.as_ref().clone()),
                roles: self.security.then(|| next.roles.as_ref().clone()),
                memberships: self.security.then(|| next.memberships.as_ref().clone()),
                routine_sources: self
                    .routine_metadata
                    .then(|| next.routine_sources.as_ref().clone()),
                routine_source_stale: self
                    .routine_metadata
                    .then(|| next.routine_source_stale.as_ref().clone()),
                routines: self
                    .routine_metadata
                    .then(|| next.routines.as_ref().clone()),
                triggers: self
                    .routine_metadata
                    .then(|| next.triggers.as_ref().clone()),
                catalog_epoch: next.catalog_epoch,
                security_epoch: next.security_epoch,
                next_id: next.next_id,
                writes,
                receipt_scope: scope_id.as_ref().to_owned(),
                receipt: receipt.clone(),
                audit: Vec::new(),
                audit_policy: self.security.then_some(next.audit_policy),
            };
            // Index metadata may rederive more rows than one WAL record permits.
            // Publish that canonical state through the same atomic snapshot boundary.
            let bytes = if self.metadata {
                match encode_snapshot_bounded(&batch, storage::MAX_BATCH_BYTES as u64) {
                    Ok(bytes) => Some(bytes),
                    Err(Error::ResourceLimit(reason)) if reason == "snapshot bytes" => None,
                    Err(error) => return Err(error),
                }
            } else {
                Some(encode(&batch)?)
            };
            let store = inner.store.as_mut().ok_or(Error::StorageUnavailable)?;
            let result = if let Some(bytes) = bytes {
                appended = bytes.len();
                store.append_unsynced(&bytes)
            } else {
                checkpointed = true;
                let state = durable_state(&next);
                // Earlier commits of this batch are made durable first, so a failed snapshot
                // cannot take them with it.
                store.sync().and_then(|()| {
                    store.checkpoint_with(|writer| {
                        serde_json::to_writer(writer, &state_snapshot(&state))
                            .map_err(std::io::Error::other)
                    })
                })
            };
            if let Err(e) = result {
                inner.stopped = true;
                return Err(e.into());
            }
        }
        inner.next_expiry = next_expiry;
        inner.receipt_prune_at = receipt_prune_at;
        let grown = memory_layer(&next).saturating_sub(memory_layer(&inner.state));
        inner.state = next;
        if durable {
            if checkpointed {
                inner.durable_since_checkpoint = 0;
                inner.wal_since_checkpoint = 0;
                inner.layer_since_checkpoint = 0;
            } else {
                inner.durable_since_checkpoint += 1;
                inner.wal_since_checkpoint = inner.wal_since_checkpoint.saturating_add(appended);
                inner.layer_since_checkpoint = inner.layer_since_checkpoint.saturating_add(grown);
            }
            // A run checkpoint writes the changes held in memory as a new run (merging runs
            // only now and then), so it runs once the log or the memory layer has grown by
            // `Budget::layer`, whichever is first, or, after 64 commits,
            // earlier for a small database: at half its size,
            // taken as the memory layer's estimate plus 1 KiB per run entry (the estimate
            // adds 1 KiB per row, more than a small row's log record, so the full estimate
            // could stay ahead of the log forever).
            // The run and snapshot are written on their own thread from the state as of now
            // (`CheckpointJob`): here the log is only synced and sealed, and commits go on
            // into a new one meanwhile. The snapshot still rewrites the derived entries
            // whole at each checkpoint.
            let layer = self.database.limits.budget().layer;
            if inner.checkpoint.is_none()
                && !crowded(inner)
                && (inner.wal_since_checkpoint >= layer
                    || inner.layer_since_checkpoint >= layer
                    || inner.durable_since_checkpoint >= 64
                        && inner.wal_since_checkpoint.saturating_mul(2)
                            >= inner.state.records.hot_bytes().saturating_add(
                                inner
                                    .state
                                    .records
                                    .runs()
                                    .iter()
                                    .map(|run| run.entries() as usize)
                                    .sum::<usize>()
                                    .saturating_mul(1024),
                            ))
            {
                let horizon = self.database.limits.receipt_expired_horizon_seconds;
                let mergeable = mergeable(inner);
                let started = (|| -> Result<CheckpointJob> {
                    let store = inner.store.as_mut().ok_or(Error::StorageUnavailable)?;
                    // This commit and the batch before it are made durable first: a fault
                    // then stops service without losing them.
                    store.sync()?;
                    let rotation = store.rotate_log()?;
                    let from = inner.state.clone();
                    let job = (rotation.clone(), from.clone());
                    #[cfg(test)]
                    let gate = self.database.checkpoint_gate.clone();
                    let work = std::thread::Builder::new()
                        .name("checkpoint".into())
                        .spawn(move || {
                            #[cfg(test)]
                            drop(gate.read());
                            write_background(&job.1, &job.0, horizon, mergeable)
                        })
                        .map_err(|_| Error::StorageUnavailable)?;
                    Ok(CheckpointJob {
                        rotation,
                        from,
                        work,
                    })
                })();
                match started {
                    Ok(job) => {
                        inner.checkpoint = Some(job);
                        inner.durable_since_checkpoint = 0;
                        inner.wal_since_checkpoint = 0;
                        inner.layer_since_checkpoint = 0;
                    }
                    Err(_) => inner.stopped = true,
                }
            }
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod snapshot_allocation_tests {
    use super::*;

    #[test]
    fn large_index_commit_shares_values_and_recovers_atomic_snapshot_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::open(directory.path(), [7; 32]).unwrap();
        let session = db.admin_session("tenant");
        let mut setup = db.begin(&session).unwrap();
        setup
            .create_table(Table::new(
                "large",
                vec![
                    Column {
                        name: "id".into(),
                        data_type: DataType::Int,
                        nullable: false,
                    },
                    Column {
                        name: "payload".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    },
                ],
                vec!["id".into()],
                StoragePolicy::Durable,
            ))
            .unwrap();
        setup.commit("large-schema").unwrap();
        // Derived-row rewrites exceed the unchanged 64 MiB WAL-record limit.
        for batch in 0..14 {
            let mut tx = db.begin(&session).unwrap();
            for id in batch * 5..batch * 5 + 5 {
                tx.insert(
                    "large",
                    Row::from([
                        ("id".into(), Value::Int(id)),
                        ("payload".into(), Value::Text("x".repeat(1024 * 1024))),
                    ]),
                )
                .unwrap();
            }
            tx.commit(format!("large-load-{batch}")).unwrap();
        }
        let mut tx = db.begin(&session).unwrap();
        // A row still in memory: the load passes the memory-layer checkpoint trigger, and a
        // row read from a run is decoded afresh, so only rows in memory can share values.
        let (key, row) = tx.snapshot.records.changed().next().unwrap();
        let values = row.row.clone();
        let index = |name: &str| OrderedIndex {
            name: name.into(),
            columns: vec!["id".into()],
            unique: false,
            state: IndexState::Ready,
        };
        tx.create_index("large", index("first")).unwrap();
        assert!(values.ptr_eq(&tx.working.records.get(&key).unwrap().unwrap().row));
        assert!(tx.commit("large-index").unwrap().durable);
        db.inner
            .lock()
            .unwrap()
            .store
            .as_mut()
            .unwrap()
            .set_fault(Some(storage::FaultPoint::AfterManifestInstall));
        let mut tx = db.begin(&session).unwrap();
        tx.create_index("large", index("uncertain")).unwrap();
        assert_eq!(tx.commit("uncertain-index"), Err(Error::CommitUnknown));
        drop(db);
        let db = Database::open(directory.path(), [7; 32]).unwrap();
        let session = db.admin_session("tenant");
        assert!(
            db.lookup_receipt(&session, "large-index")
                .unwrap()
                .unwrap()
                .durable
        );
        assert!(
            db.lookup_receipt(&session, "uncertain-index")
                .unwrap()
                .unwrap()
                .durable
        );
        let mut tx = db.begin(&session).unwrap();
        for name in ["first", "uncertain"] {
            assert_eq!(
                tx.lookup_index("large", name, &vec![Value::Int(69)])
                    .unwrap()
                    .rows
                    .len(),
                1
            );
        }
        drop(tx);
        db.check_integrity().unwrap();
    }

    #[test]
    fn streamed_state_decoder_supports_legacy_and_both_envelope_field_orders() {
        let state = State {
            sequence: 42,
            ..State::default()
        };
        let legacy = String::from_utf8(encode(&state).unwrap()).unwrap();
        let restored: RestoredSnapshot = serde_json::from_str(&legacy).unwrap();
        assert_eq!((restored.version, restored.state.sequence), (1, 42));
        for version in [2, 3, 4] {
            for bytes in [
                format!("{{\"version\":{version},\"state\":{legacy}}}"),
                format!("{{\"state\":{legacy},\"version\":{version}}}"),
            ] {
                let restored: RestoredSnapshot = serde_json::from_reader(bytes.as_bytes()).unwrap();
                assert_eq!((restored.version, restored.state.sequence), (version, 42));
            }
        }
        assert!(
            serde_json::from_str::<RestoredSnapshot>(&format!(
                "{{\"version\":99,\"state\":{legacy}}}"
            ))
            .is_err()
        );
    }

    #[test]
    fn legacy_metadata_is_backed_up_and_verified_before_upgraded_writes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("database");
        let key = [45; 32];
        let (mut store, _) = storage::Store::open(&path, key).unwrap();
        let legacy = encode_snapshot(&State::default()).unwrap();
        store.checkpoint(&legacy).unwrap();
        drop(store);
        let database = Database::open(&path, key).unwrap();
        let backups: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains("pre-studio-v3")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        let (backup, recovered) = storage::Store::open(&backups[0], key).unwrap();
        assert_eq!(recovered.checkpoint.as_deref(), Some(legacy.as_slice()));
        assert!(recovered.batches.is_empty());
        drop(backup);
        database
            .checkpoint(&database.admin_session("tenant"))
            .unwrap();
        drop(database);
        let (_, upgraded) = storage::Store::open(&path, key).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&upgraded.checkpoint.unwrap()).unwrap();
        assert_eq!(snapshot["version"], 3);
        assert!(
            serde_json::from_value::<State>(snapshot).is_err(),
            "legacy binaries must reject the new envelope"
        );
    }

    #[test]
    fn non_power_of_two_snapshot_preserves_format_without_buffer_doubling() {
        let payload =
            serde_json::json!({"payload":"x".repeat(5*1024*1024+137),"escaped":"\"\n\u{0000}"});
        let expected = encode(&payload).unwrap();
        let encoded = encode_snapshot(&payload).unwrap();
        assert_eq!(encoded, expected);
        assert_eq!(encoded.capacity(), encoded.len());
        let directory = tempfile::tempdir().unwrap();
        let (mut store, _) = storage::Store::open(directory.path(), [7; 32]).unwrap();
        store
            .checkpoint_with(|writer| {
                serde_json::to_writer(writer, &payload).map_err(std::io::Error::other)
            })
            .unwrap();
        drop(store);
        let (_, recovered) = storage::Store::open(directory.path(), [7; 32]).unwrap();
        assert_eq!(recovered.checkpoint.unwrap(), expected);
    }

    #[test]
    fn snapshot_size_and_serialization_fail_before_persistence() {
        assert!(matches!(
            encode_snapshot_bounded(&"too large", 4),
            Err(Error::ResourceLimit(_))
        ));
        assert!(matches!(
            encode_snapshot(&Value::Float(f64::NAN)),
            Err(Error::Validation(_))
        ));
    }
}

impl Transaction {
    pub fn register_type(&mut self, name: &str, data_type: DataType) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            validate_type_definition(&data_type, 0)?;
            if !valid_name(name) || tx.working.named_types.contains_key(name) {
                return Err(Error::Constraint);
            }
            tx.working.named_types.insert(name.into(), data_type);
            tx.metadata = true;
            Ok(())
        })
    }
    pub fn named_type(&self, name: &str) -> Result<DataType> {
        self.working
            .named_types
            .get(name)
            .cloned()
            .ok_or(Error::NotFound)
    }
    pub fn register_json_schema(
        &mut self,
        name: &str,
        version: u64,
        schema: serde_json::Value,
    ) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            crate::json::validate_schema_definition(&schema)?;
            if name.is_empty()
                || version == 0
                || tx
                    .working
                    .schemas
                    .get(name)
                    .is_some_and(|v| v.contains_key(&version))
            {
                return Err(Error::Constraint);
            }
            tx.working
                .schemas
                .entry(name.into())
                .or_default()
                .insert(version, schema);
            tx.metadata = true;
            Ok(())
        })
    }
    pub fn json_schema(&self, name: &str, version: u64) -> Result<serde_json::Value> {
        self.working
            .schemas
            .get(name)
            .and_then(|v| v.get(&version))
            .cloned()
            .ok_or(Error::NotFound)
    }
    pub fn register_routine(&mut self, routine: Routine) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            if routine.name.is_empty() || routine.params.len() > 256 || routine.body.len() > 10_000
            {
                return Err(Error::Validation("routine definition limits".into()));
            }
            if tx.working.routine_sources.contains_key(&routine.name)
                && tx.working.routines.get(&routine.name) != Some(&routine)
            {
                tx.working.routine_source_stale.insert(routine.name.clone());
            }
            tx.working.routines.insert(routine.name.clone(), routine);
            tx.routine_metadata = true;
            Ok(())
        })
    }
    pub fn register_trigger(&mut self, trigger: Trigger) -> Result<()> {
        self.statement(|tx| {
            if !tx.session.admin {
                return Err(Error::Denied);
            }
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            tx.table(&trigger.table)?;
            tx.routine(&trigger.routine)?;
            if tx.working.triggers.iter().any(|t| {
                t.name == trigger.name
                    || (t.table == trigger.table
                        && t.event == trigger.event
                        && t.timing == trigger.timing
                        && t.order == trigger.order)
            }) {
                return Err(Error::Validation(
                    "trigger name or ordering collision".into(),
                ));
            }
            tx.working.triggers.push(trigger);
            tx.routine_metadata = true;
            Ok(())
        })
    }
    pub(crate) fn routine(&self, name: &str) -> Result<Routine> {
        self.working
            .routines
            .get(name)
            .cloned()
            .ok_or(Error::NotFound)
    }
    pub(crate) fn authorize_routine(&self, name: &str) -> Result<()> {
        self.check_epoch()?;
        if self.session.admin {
            return Ok(());
        }
        if self
            .access_for(
                &self.session.principal,
                &self.session.tenant,
                &format!("@routine:{name}"),
            )?
            .candidates
            .iter()
            .any(|p| p.read)
        {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
    fn fire_triggers(
        &mut self,
        table: &str,
        event: TriggerEvent,
        timing: TriggerTiming,
        old: Option<Row>,
        new: &mut LabeledRow,
    ) -> Result<()> {
        let mut triggers = self
            .working
            .triggers
            .iter()
            .filter(|t| t.table == table && t.event == event && t.timing == timing)
            .cloned()
            .collect::<Vec<_>>();
        triggers.sort_by_key(|t| t.order);
        for trigger in triggers {
            if self.active_triggers.contains(&trigger.name) {
                return Err(Error::Validation("recursive trigger chain".into()));
            }
            let routine = self.routine(&trigger.routine)?;
            self.check_trigger_reads(table, &routine.body, 0)?;
            if !routine.params.is_empty() {
                return Err(Error::Validation(
                    "trigger routine must have no parameters".into(),
                ));
            }
            self.active_triggers.push(trigger.name.clone());
            let mut env = LabeledRow::default();
            if let Some(old) = &old {
                let p = self.table(table)?.storage.provenance();
                for (k, v) in old {
                    env.fields
                        .insert(format!("OLD.{k}"), Datum::derived(v.clone(), [p]));
                }
            }
            let before = new.clone();
            let result = self.run_routine(&routine, &mut env, new);
            self.active_triggers.pop();
            result?;
            if timing == TriggerTiming::After && *new != before {
                return Err(Error::Validation("AFTER trigger cannot modify NEW".into()));
            }
        }
        Ok(())
    }
    fn check_trigger_reads(&self, table: &str, ops: &[Instruction], depth: usize) -> Result<()> {
        if depth > self.database.limits.routine_frames {
            return Err(Error::ResourceLimit("routine dependencies".into()));
        }
        fn expr(tx: &Transaction, t: &str, e: &Expr) -> Result<()> {
            match e {
                Expr::Column(n) => {
                    if let Some(f) = n.strip_prefix("NEW.").or_else(|| n.strip_prefix("OLD.")) {
                        tx.check_field(t, f)?;
                    }
                }
                Expr::Binary { left, right, .. } => {
                    expr(tx, t, left)?;
                    expr(tx, t, right)?;
                }
                Expr::Not(e) | Expr::IsNull(e) => expr(tx, t, e)?,
                Expr::Call { args, .. } => {
                    for e in args {
                        expr(tx, t, e)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        for op in ops {
            match op {
                Instruction::Let { value, .. } | Instruction::Return(value) => {
                    expr(self, table, value)?
                }
                Instruction::SetNew { field, value } => {
                    self.check_write_targets(table, std::iter::once(field))?;
                    expr(self, table, value)?;
                }
                Instruction::If {
                    condition,
                    then_body,
                    else_body,
                } => {
                    expr(self, table, condition)?;
                    self.check_trigger_reads(table, then_body, depth + 1)?;
                    self.check_trigger_reads(table, else_body, depth + 1)?;
                }
                Instruction::TryCatch { body, handler } => {
                    self.check_trigger_reads(table, body, depth + 1)?;
                    self.check_trigger_reads(table, handler, depth + 1)?;
                }
                Instruction::ForEach { body, .. } => {
                    self.check_trigger_reads(table, body, depth + 1)?
                }
                Instruction::Insert { fields, .. } | Instruction::Put { fields, .. } => {
                    for e in fields.values() {
                        expr(self, table, e)?;
                    }
                }
                Instruction::Delete { key, .. } => {
                    for e in key {
                        expr(self, table, e)?;
                    }
                }
                Instruction::Call { routine, args } => {
                    for e in args {
                        expr(self, table, e)?;
                    }
                    self.check_trigger_reads(table, &self.routine(routine)?.body, depth + 1)?;
                }
                Instruction::Raise => {}
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyProgress {
    pub copied: usize,
    pub complete: bool,
    pub cancelled: bool,
    pub receipts: Vec<CommitReceipt>,
}
pub struct CopyJob {
    database: Database,
    session: Session,
    source: Transaction,
    source_name: String,
    destination: String,
    rows: Vec<LabeledRow>,
    offset: usize,
    chunk_rows: usize,
    cancelled: bool,
    receipts: Vec<CommitReceipt>,
    completed: BTreeMap<String, (usize, usize)>,
}
impl Database {
    pub fn start_copy(
        &self,
        s: &Session,
        source: &str,
        destination: &str,
        chunk_rows: usize,
    ) -> Result<CopyJob> {
        self.require_writable()?;
        if chunk_rows == 0 || chunk_rows > 1000 {
            return Err(Error::ResourceLimit("copy chunk rows 1..1000".into()));
        }
        let mut tx = self.begin(s)?;
        let a = tx.table(source)?;
        let b = tx.table(destination)?;
        if a.storage != StoragePolicy::MemoryOnly
            || b.storage != StoragePolicy::Durable
            || a.columns.len() != b.columns.len()
            || !a.columns.iter().zip(&b.columns).all(|(a, b)| {
                a.name == b.name
                    && a.nullable == b.nullable
                    && (a.data_type == b.data_type
                        || matches!(
                            (&a.data_type, &b.data_type),
                            (
                                DataType::ObjectStorage { .. },
                                DataType::ObjectStorage { .. }
                            )
                        ))
            })
            || a.primary_key != b.primary_key
        {
            return Err(Error::Validation(
                "copy requires compatible volatile source and durable destination".into(),
            ));
        }
        tx.policy(source, false)?;
        tx.policy(destination, true)?;
        let allowed = tx.export_authorized(source)?;
        if !allowed {
            return Err(Error::Denied);
        }
        for c in &a.columns {
            tx.check_field(source, &c.name)?;
        }
        let rows = tx.export_rows(source)?;
        if rows.len().div_ceil(chunk_rows) > 1000 {
            return Err(Error::ResourceLimit(
                "copy requires at most 1000 chunks; increase chunk_rows".into(),
            ));
        }
        Ok(CopyJob {
            database: self.clone(),
            session: s.clone(),
            source: tx,
            source_name: source.into(),
            destination: destination.into(),
            rows,
            offset: 0,
            chunk_rows,
            cancelled: false,
            receipts: vec![],
            completed: BTreeMap::new(),
        })
    }
}
impl CopyJob {
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }
    pub fn progress(&self) -> CopyProgress {
        CopyProgress {
            copied: self.offset,
            complete: self.offset == self.rows.len(),
            cancelled: self.cancelled,
            receipts: self.receipts.clone(),
        }
    }
    pub fn next_chunk(&mut self, request_id: &str) -> Result<CopyProgress> {
        if self.cancelled {
            return Err(Error::Cancelled);
        }
        self.source.charge(1)?;
        self.source.check_epoch()?;
        if !self.source.export_authorized(&self.source_name)? {
            return Err(Error::Denied);
        }
        if let Some((offset, count)) = self.completed.get(request_id) {
            return Ok(CopyProgress {
                copied: *offset,
                complete: *offset == self.rows.len(),
                cancelled: false,
                receipts: self.receipts[..*count].to_vec(),
            });
        }
        if self.offset == self.rows.len() {
            return Ok(self.progress());
        }
        let end = (self.offset + self.chunk_rows).min(self.rows.len());
        let mut tx = self.database.begin(&self.session)?;
        tx.audit_operation = Some("volatile_export".into());
        let mut bytes = 0usize;
        for row in &self.rows[self.offset..end] {
            bytes += encode(&row.values())?.len();
            if bytes > self.database.limits.request_bytes {
                return Err(Error::ResourceLimit("copy chunk bytes".into()));
            }
            // This is the sole authorized declassification boundary. Trigger reads keep their own labels.
            tx.insert(&self.destination, row.values())?;
        }
        let receipt = tx.commit(request_id)?;
        self.receipts.push(receipt);
        self.offset = end;
        self.completed
            .insert(request_id.to_owned(), (self.offset, self.receipts.len()));
        Ok(self.progress())
    }
}

fn remove_json_path(v: &mut serde_json::Value, path: &str) -> Result<()> {
    use crate::json::PathPart;
    let parts = crate::json::compile_path(path)?;
    if parts.is_empty() {
        *v = serde_json::Value::Null;
        return Ok(());
    }
    let mut current = v;
    for part in &parts[..parts.len() - 1] {
        let next = match part {
            PathPart::Key(k) => current.as_object_mut().and_then(|v| v.get_mut(k)),
            PathPart::Index(i) => current.as_array_mut().and_then(|v| v.get_mut(*i)),
        };
        let Some(next) = next else { return Ok(()) };
        current = next;
    }
    match parts.last().expect("nonempty path") {
        PathPart::Key(k) => {
            if let Some(v) = current.as_object_mut() {
                v.remove(k);
            }
        }
        PathPart::Index(i) => {
            if let Some(v) = current.as_array_mut().and_then(|v| v.get_mut(*i)) {
                *v = serde_json::Value::Null;
            }
        }
    }
    Ok(())
}
fn set_json_path(
    value: &mut serde_json::Value,
    parts: &[crate::json::PathPart],
    replacement: Option<serde_json::Value>,
) -> Result<()> {
    use crate::json::PathPart;
    if parts.is_empty() {
        *value = replacement.ok_or_else(|| Error::Validation("cannot remove JSON root".into()))?;
        return Ok(());
    }
    let mut current = value;
    for part in &parts[..parts.len() - 1] {
        current = match part {
            PathPart::Key(k) => current.as_object_mut().and_then(|v| v.get_mut(k)),
            PathPart::Index(i) => current.as_array_mut().and_then(|v| v.get_mut(*i)),
        }
        .ok_or_else(|| Error::Validation("JSON patch parent missing".into()))?;
    }
    match parts.last().expect("nonempty path") {
        PathPart::Key(k) => {
            let o = current
                .as_object_mut()
                .ok_or_else(|| Error::Validation("JSON patch object parent".into()))?;
            if let Some(v) = replacement {
                o.insert(k.clone(), v);
            } else if o.remove(k).is_none() {
                return Err(Error::Validation("JSON patch path missing".into()));
            }
        }
        PathPart::Index(i) => {
            let a = current
                .as_array_mut()
                .ok_or_else(|| Error::Validation("JSON patch array parent".into()))?;
            if *i >= a.len() {
                return Err(Error::Validation("JSON patch array bound".into()));
            }
            if let Some(v) = replacement {
                a[*i] = v;
            } else {
                a.remove(*i);
            }
        }
    }
    Ok(())
}
fn check_hidden_paths(policy: &AccessPolicy, old: Option<&Row>, new: &Row) -> Result<()> {
    for (field, paths) in &policy.denied_paths {
        for path in paths {
            let at = |v: Option<&Value>| -> Result<Option<serde_json::Value>> {
                match v {
                    Some(Value::Json(v)) => Ok(crate::json_path(v, path)?.cloned()),
                    _ => Ok(None),
                }
            };
            if at(old.and_then(|r| r.get(field)))? != at(new.get(field))? {
                return Err(Error::Denied);
            }
        }
    }
    Ok(())
}
fn validate_type_definition(t: &DataType, depth: usize) -> Result<()> {
    if depth > 32 {
        return Err(Error::ResourceLimit("type nesting".into()));
    }
    match t {
        DataType::ObjectStorage { connection } => {
            if depth != 0 {
                return Err(Error::Unsupported("nested object-storage types".into()));
            }
            if connection.as_ref().is_some_and(|name| {
                name.is_empty()
                    || name.len() > 128
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            }) {
                return Err(Error::Validation("storage connection name".into()));
            }
        }
        DataType::Decimal { precision, scale }
            if *precision == 0 || *precision > 38 || scale > precision =>
        {
            return Err(Error::Validation("decimal precision or scale".into()));
        }
        DataType::Array(t) => validate_type_definition(t, depth + 1)?,
        DataType::Domain {
            name,
            base,
            check,
            round,
        } => {
            if !valid_name(name) {
                return Err(Error::Validation("domain name".into()));
            }
            if round.is_some_and(|digits| {
                digits > 5 || !matches!(**base, DataType::Time | DataType::Timestamp)
            }) {
                return Err(Error::Validation(
                    "fractional-second precision needs a TIME or TIMESTAMP base and 0 to 5 digits"
                        .into(),
                ));
            }
            validate_type_definition(base, depth + 1)?;
            if let Some(e) = check {
                let _ = crate::model::domain_expression(e, &Value::Null, 0)?;
            }
        }
        DataType::Enum(labels)
            if labels.is_empty()
                || labels.iter().collect::<BTreeSet<_>>().len() != labels.len() =>
        {
            return Err(Error::Validation("enum labels".into()));
        }
        DataType::Json { schema: Some(s) } => crate::json::validate_schema_definition(s)?,
        _ => {}
    }
    Ok(())
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn index_exists(t: &Table, name: &str) -> bool {
    t.indexes.iter().any(|i| i.name == name)
        || t.search.iter().any(|i| i.name == name)
        || t.json_indexes.iter().any(|i| i.name == name)
}
fn orderable(t: &DataType) -> bool {
    match t {
        DataType::Array(_)
        | DataType::Json { .. }
        | DataType::ObjectStorage { .. }
        | DataType::Interval => false,
        DataType::Domain { base, .. } => orderable(base),
        _ => true,
    }
}
/// `SET NULL` needs nullable non-key columns; edge endpoints are never null.
pub(crate) fn validate_referential_actions(table: &Table) -> Result<()> {
    for fk in &table.foreign_keys {
        if fk.on_delete == ReferentialAction::SetNull
            && fk.columns.iter().any(|c| {
                table.primary_key.contains(c)
                    || table.columns.iter().any(|x| &x.name == c && !x.nullable)
            })
        {
            return Err(Error::Validation(
                "SET NULL foreign-key columns must be nullable and outside the primary key".into(),
            ));
        }
    }
    if table
        .edge
        .as_ref()
        .is_some_and(|e| e.on_delete == ReferentialAction::SetNull)
    {
        return Err(Error::Validation(
            "edge endpoints cannot be set null; use RESTRICT or CASCADE".into(),
        ));
    }
    Ok(())
}
fn validate_initial_indexes(t: &mut Table) -> Result<()> {
    let columns = &t.columns;
    let checked = |names: &[String]| -> Result<()> {
        if names.is_empty()
            || names.iter().any(|n| {
                columns
                    .iter()
                    .find(|c| &c.name == n)
                    .is_none_or(|c| !orderable(&c.data_type))
            })
        {
            Err(Error::Validation("index key columns or types".into()))
        } else {
            Ok(())
        }
    };
    checked(&t.primary_key)?;
    for u in &t.unique {
        checked(u)?;
    }
    let mut names = BTreeSet::new();
    for i in &mut t.indexes {
        if !valid_name(&i.name) || !names.insert(i.name.clone()) {
            return Err(Error::Validation("index name collision".into()));
        }
        checked(&i.columns)?;
        i.state = IndexState::Ready;
        if i.unique {
            t.unique.push(i.columns.clone());
        }
    }
    for i in &mut t.json_indexes {
        if !valid_name(&i.name)
            || !names.insert(i.name.clone())
            || !columns
                .iter()
                .any(|c| c.name == i.field && matches!(c.data_type, DataType::Json { .. }))
        {
            return Err(Error::Validation("JSON index definition".into()));
        }
        crate::json::compile_path(&i.path)?;
        validate_type_definition(&i.data_type, 0)?;
        i.state = IndexState::Ready;
    }
    for i in &mut t.search {
        if !valid_name(&i.name)
            || !names.insert(i.name.clone())
            || i.fields.is_empty()
            || i.fields.iter().any(|(f, w)| {
                !w.is_finite()
                    || *w <= 0.0
                    || (related::related_field(f).is_none()
                        && !columns
                            .iter()
                            .any(|c| &c.name == f && c.data_type == DataType::Text))
            })
            || !i.k1.is_finite()
            || i.k1 <= 0.0
            || !i.b.is_finite()
            || !(0.0..=1.0).contains(&i.b)
        {
            return Err(Error::Validation("search index definition".into()));
        }
        search::normalize_index(i)?;
        search::validate_settings(columns, i)?;
    }
    Ok(())
}
fn derive(t: &Table, row: &Row) -> Result<Derived> {
    let mut d = Derived::default();
    for i in &t.indexes {
        let key = i
            .columns
            .iter()
            .map(|c| row.get(c).cloned().unwrap_or(Value::Null))
            .collect::<Vec<_>>();
        if key.contains(&Value::Null) {
            continue;
        }
        d.ordered
            .push(format!("{}:{}", i.name, hex(&encode_key(&key)?)));
    }
    for i in &t.json_indexes {
        let Some(Value::Json(v)) = row.get(&i.field) else {
            continue;
        };
        if let Some(v) = crate::json_path(v, &i.path)? {
            let v = crate::expression::json_scalar(v)?;
            if v == Value::Null {
                continue;
            }
            validate_value(&i.data_type, &v)?;
            d.ordered
                .push(format!("{}:{}", i.name, hex(&encode_key(&vec![v])?)));
        }
    }
    for i in &t.search {
        // Related fields are derived from other rows, in `related::derive_row`.
        for f in i
            .fields
            .keys()
            .filter(|f| related::related_field(f).is_none())
        {
            let text = row
                .get(f)
                .ok_or_else(|| Error::Validation("search field".into()))?;
            if text == &Value::Null {
                continue;
            }
            let words = search::analyze(&i.analyzer, text.text()?)?;
            let scope = format!("{}:{f}", i.name);
            d.lengths.insert(scope.clone(), words.len());
            let mut posting = BTreeMap::<String, Vec<usize>>::new();
            for (pos, word) in words.into_iter().enumerate() {
                if !i.stop_words.contains(&word) {
                    posting.entry(word).or_default().push(pos);
                }
            }
            d.terms.insert(scope, posting);
        }
    }
    if let Some(e) = &t.edge {
        for (dir, columns) in [("out", &e.from_columns), ("in", &e.to_columns)] {
            let key = columns
                .iter()
                .map(|c| row.get(c).cloned().ok_or(Error::Constraint))
                .collect::<Result<Vec<_>>>()?;
            d.adjacency
                .push(format!("{dir}:{}", hex(&encode_key(&key)?)));
        }
    }
    d.codes = facet_codes(t, row);
    Ok(d)
}

/// `row` with its facet codes, for a posting to hold: a record read from a run has none.
fn coded(table: &Table, row: Arc<StoredRow>) -> Arc<StoredRow> {
    if row.derived.codes.len() == table.columns.len() || table.search.is_empty() {
        return row;
    }
    let mut row = Arc::unwrap_or_clone(row);
    row.derived.codes = facet_codes(table, &row.row);
    Arc::new(row)
}

/// The facet code of every column of a search-indexed table, in column order; none otherwise.
fn facet_codes(t: &Table, row: &Row) -> Vec<u128> {
    if t.search.is_empty() {
        return Vec::new();
    }
    t.columns
        .iter()
        .map(|c| row.get(&c.name).map_or(0, facet_code))
        .collect()
}

/// A value as one exact facet bucket: its key encoding (as `bucket_key` gives it) behind its
/// length, when that fits in 16 bytes; 0, never a code, when it does not or the value is
/// not a single bucket. Equal codes are equal encodings, so nothing collides.
fn facet_code(value: &Value) -> u128 {
    if !matches!(
        value,
        Value::Bool(_) | Value::Int(_) | Value::Text(_) | Value::Timestamp(_)
    ) {
        return 0;
    }
    match crate::model::encode_values(std::iter::once(value)) {
        Ok(bytes) if bytes.len() < 16 => {
            let mut packed = [0u8; 16];
            packed[0] = bytes.len() as u8;
            packed[1..=bytes.len()].copy_from_slice(&bytes);
            u128::from_be_bytes(packed)
        }
        _ => 0,
    }
}

fn access_prefix(t: &Table, tenant: &str, family: &str) -> String {
    format!("{}:{}:{family}:", t.id, hex(tenant.as_bytes()))
}
/// Entry of one alternate key: its column list and encoded values; `None` when any is NULL.
/// Column names are ASCII identifiers, so the separators cannot occur in them.
fn unique_entry(columns: &[String], row: &Row) -> Result<Option<String>> {
    let Some(key) = columns
        .iter()
        .map(|c| row.get(c).filter(|v| **v != Value::Null).cloned())
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    Ok(Some(format!(
        "{}:{}",
        columns.join(","),
        hex(&encode_key(&key)?)
    )))
}
/// Search postings, from the tables that have search indexes only: the one derived structure
/// not saved with a run, since each posting holds its record.
/// ponytail: this reads every row of search-indexed tables at open; postings that name their
/// record instead of holding it (the search-segment rework) remove that.
fn build_impacts(s: &State) -> Result<Totals> {
    let mut totals = Totals {
        impact_limit: s.totals.impact_limit,
        ..Totals::default()
    };
    'tables: for table in s.tables.values().filter(|t| !t.search.is_empty()) {
        for row in table_rows(&s.records, table) {
            let row = row?;
            let row = coded(table, row);
            let key = record_key(table, &row.tenant, &row.key)?;
            totals.add_impacts(table, &row, &key);
            if totals.impacts_disabled {
                break 'tables;
            }
        }
    }
    Ok(totals)
}

/// The index entries of every record, over the runs `s` reads.
fn build_access(s: &State) -> Result<Access> {
    let mut derived = Vec::new();
    for entry in s.records.iter() {
        let (k, r) = entry?;
        let Some(t) = s.tables.get(&r.table) else {
            continue;
        };
        visit_access_keys(t, &r, s.text_postings, |key| derived.push((key, k.clone())));
    }
    shared_state::rederived(s.records.runs(), derived)
}

/// An index entry as the recent-writes window and read footprints name it: behind `~`,
/// which sorts after every hex digit a record identity starts with, so a record range never
/// takes in an entry and an entry range never takes in a record.
fn entry_footprint(entry: &str) -> Identity {
    format!("~{entry}").into()
}

/// Adds the index entries `row` holds (unique, ordered and adjacency) to `out`, as footprints.
fn changed_entries(state: &State, row: &StoredRow, out: &mut Vec<Identity>) {
    if let Some(table) = state.tables.get(&row.table) {
        visit_access_keys(table, row, state.text_postings, |entry| {
            out.push(entry_footprint(&entry))
        });
    }
}

fn visit_access_keys(t: &Table, r: &StoredRow, text_postings: bool, mut visit: impl FnMut(String)) {
    for columns in &t.unique {
        // A key that cannot be encoded was already refused by the write's own probe.
        if let Ok(Some(key)) = unique_entry(columns, &r.row) {
            visit(format!("{}{key}", access_prefix(t, &r.tenant, "unique")));
        }
    }
    for key in &r.derived.ordered {
        visit(format!("{}{key}", access_prefix(t, &r.tenant, "ordered")));
    }
    for key in &r.derived.adjacency {
        visit(format!("{}{key}", access_prefix(t, &r.tenant, "adjacency")));
    }
    if text_postings {
        visit_impacts(t, r, |entry, _, _| visit(entry));
    }
}

/// Search statistics one row contributes: one document for its table and tenant, and its
/// token count for every indexed text field. Zero lengths are not recorded.
fn visit_text_stats(t: &Table, r: &StoredRow, mut visit: impl FnMut(String, u64)) {
    // Only a search over this table reads them; a schema edit that adds an index rebuilds.
    if t.search.is_empty() {
        return;
    }
    let prefix = format!("{}:{}:", t.id, hex(r.tenant.as_bytes()));
    visit(format!("{prefix}n"), 1);
    for (scope, length) in &r.derived.lengths {
        if *length > 0 {
            visit(format!("{prefix}l:{scope}"), *length as u64);
        }
    }
}
fn build_text_stats(s: &State) -> Result<TextStats> {
    let mut stats = TextStats::new();
    for r in s.records.values() {
        let r = r?;
        if let Some(t) = s.tables.get(&r.table) {
            visit_text_stats(t, &r, |entry, amount| {
                *stats.entry(entry.into()).or_default() += amount
            });
        }
    }
    Ok(stats)
}

/// Canonical row and its mandatory derived references always change together.
fn replace_record(state: &mut State, key: Identity, row: Option<Arc<StoredRow>>) -> Result<()> {
    replace_record_returning(state, key, row).map(drop)
}

/// `replace_record`, returning the record replaced.
fn replace_record_returning(
    state: &mut State,
    key: Identity,
    row: Option<Arc<StoredRow>>,
) -> Result<Option<Arc<StoredRow>>> {
    let old = if let Some(row) = &row {
        state.records.insert(key.clone(), row.clone())?
    } else {
        state.records.remove(&key)?
    };
    if let Some(old) = &old {
        state.totals.count(old, false);
        if let Some(deadline) = old.expires_unix_ms {
            state.totals.expiring.remove(&(deadline, key.clone()));
        }
    }
    if let Some(row) = &row {
        state.totals.count(row, true);
        if let Some(deadline) = row.expires_unix_ms {
            state.totals.expiring.insert((deadline, key.clone()));
        }
    }
    if let Some(old) = &old
        && let Some(table) = state.tables.get(&old.table)
    {
        visit_text_stats(table, old, |entry, amount| {
            let empty = state
                .text_stats
                .get_mut(entry.as_str())
                .is_some_and(|total| {
                    *total = total.saturating_sub(amount);
                    *total == 0
                });
            if empty {
                state.text_stats.remove(entry.as_str());
            }
        });
        visit_access_keys(table, old, state.text_postings, |entry| {
            state
                .access
                .remove_reference(&entry, &key, table.storage != StoragePolicy::Durable);
        });
        let mut freed = 0usize;
        visit_impacts(table, old, |entry, _, _| {
            let mut removed = false;
            let empty = state
                .totals
                .impacts
                .get_mut(entry.as_str())
                .is_some_and(|records| {
                    removed = records.remove(&key).is_some();
                    records.is_empty()
                });
            if removed {
                freed = freed.saturating_add(impact_entry_bytes(&entry, &key));
            }
            if empty {
                state.totals.impacts.remove(entry.as_str());
            }
        });
        if freed > 0 {
            freed = freed.saturating_add(crate::model::estimate_row(&old.row));
        }
        state.totals.impact_bytes = state.totals.impact_bytes.saturating_sub(freed);
    }
    if let Some(row) = row
        && let Some(table) = state.tables.get(&row.table)
    {
        visit_text_stats(table, &row, |entry, amount| {
            *state.text_stats.entry(entry.into()).or_default() += amount;
        });
        visit_access_keys(table, &row, state.text_postings, |entry| {
            state.access.add(&entry, &key);
        });
        state.totals.add_impacts(table, &row, &key);
    }
    Ok(old)
}

impl Transaction {
    /// Ordered native lookup with policy and snapshot rechecks; NULLs use a scan fallback.
    fn lookup_index_inner(
        &mut self,
        table: &str,
        index: &str,
        key: &Key,
        fields: Option<&BTreeSet<String>>,
    ) -> Result<Relation> {
        let t = self.table(table)?;
        let columns = t
            .indexes
            .iter()
            .find(|i| i.name == index && i.state == IndexState::Ready)
            .map(|i| i.columns.clone());
        let json = t
            .json_indexes
            .iter()
            .find(|i| i.name == index && i.state == IndexState::Ready)
            .cloned();
        if let Some(cols) = &columns {
            for c in cols {
                self.check_field(table, c)?;
            }
        } else if let Some(i) = &json {
            self.check_field(table, &i.field)?;
        } else {
            return Err(Error::NotFound);
        }
        self.policy(table, false)?;
        let mut result = Relation {
            rows: vec![],
            provenance: t.storage.provenance(),
        };
        if key.contains(&Value::Null) {
            return Err(Error::Unsupported("NULL index key; use a scan".into()));
        }
        let lookup = format!(
            "{}{index}:{}",
            access_prefix(&t, &self.session.tenant, "ordered"),
            hex(&encode_key(key)?)
        );
        // The entry, and so every record that holds or comes to hold the key.
        let footprint = entry_footprint(&lookup);
        self.read_range(
            table,
            std::ops::Bound::Included(footprint.clone()),
            std::ops::Bound::Included(footprint),
        );
        let refs = self.working.access.get(&lookup)?;
        for k in &refs {
            self.charge(1)?;
            let Some(r) = self.working.records.get(k)? else {
                continue;
            };
            let policy = self.row_policy(&t.name, false)?;
            if let Some(row) = self.authorized_projected(&t, &r, &policy, fields)? {
                result.provenance = result.provenance.union(row.provenance);
                result.rows.push(row);
            }
        }
        result.provenance = result.provenance.union(self.control);
        Ok(result)
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub key: Key,
    pub row: LabeledRow,
    pub score: f64,
    /// The stored record of a match whose `row` was not built: a structured request reads
    /// the few columns it needs from here and builds rows for its page only.
    stored: Option<Arc<StoredRow>>,
}
#[derive(Debug, Clone)]
pub struct SearchResults {
    pub hits: Vec<SearchHit>,
    pub provenance: Provenance,
    /// Records that matched, before `limit` cut the list to `hits`.
    pub matched: usize,
    /// Facet counts taken while merging, one per column asked for; `None` when this path
    /// did not count, and `hits` then holds every match.
    counted: Option<Vec<CodeTally>>,
}
/// An equality filter answered on each posting by facet code instead of by its index: the
/// filter's column and the codes of its values, all nonzero.
struct CodeFilter<'f> {
    column: usize,
    codes: Vec<u128>,
    filter: &'f SearchFilter,
}
/// Whether `record` passes every filter of `coded`. Equal codes mean equal key encodings, so
/// a record coded for the table's columns passes exactly when its code is one of the
/// filter's; a value without a code is never equal to one with a code. A record whose codes
/// do not cover the columns is checked on its row.
fn passes_codes(columns: usize, coded: &[CodeFilter], record: &StoredRow) -> Result<bool> {
    let codes = &record.derived.codes;
    for f in coded {
        let pass = if codes.len() == columns {
            f.codes.contains(&codes[f.column])
        } else {
            let value = record.row.get(f.filter.field()).unwrap_or(&Value::Null);
            f.filter.accepts_value(value)?
        };
        if !pass {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Matches per facet code of one column, counted while merging, each code with one record
/// that holds it to read its value from; matches without a code are counted from their rows.
#[derive(Debug, Clone, Default)]
struct CodeTally {
    few: Vec<(u128, u64, Arc<StoredRow>)>,
    many: FastMap<u128, (u64, Arc<StoredRow>)>,
    uncoded: Vec<Arc<StoredRow>>,
}
impl CodeTally {
    fn add(&mut self, code: u128, record: &Arc<StoredRow>) {
        if code == 0 {
            self.uncoded.push(record.clone());
            return;
        }
        // A facet column usually holds few values: a short list searched in place, then a
        // hash table past 32.
        if self.many.is_empty() {
            if let Some(entry) = self.few.iter_mut().find(|entry| entry.0 == code) {
                entry.1 += 1;
                return;
            }
            if self.few.len() < 32 {
                self.few.push((code, 1, record.clone()));
                return;
            }
            self.many.extend(
                self.few
                    .drain(..)
                    .map(|(code, rows, record)| (code, (rows, record))),
            );
        }
        self.many
            .entry(code)
            .or_insert_with(|| (0, record.clone()))
            .0 += 1;
    }
    /// Rows per distinct code with a record holding it; the records without a code stay.
    fn drain(&mut self) -> Vec<(u64, Arc<StoredRow>)> {
        let few = self.few.drain(..).map(|(_, rows, record)| (rows, record));
        few.chain(self.many.drain().map(|(_, held)| held)).collect()
    }
}
/// Scores of one SQL search query, reused while a statement evaluates it row by row.
struct SearchMemo {
    table: String,
    index: String,
    query: String,
    /// The record set the scores were computed from; any row write replaces its root.
    records: Records,
    control: Provenance,
    scores: BTreeMap<Vec<u8>, f64>,
    provenance: Provenance,
}
impl Transaction {
    /// Score of one row for a search query, or `None` when it does not match.
    ///
    /// SQL evaluates `SEARCH_MATCH`/`SEARCH_SCORE` once per row. The full result is kept
    /// for the current statement and reused only while the same query runs against an
    /// unchanged record set and control label, so a write between rows recomputes it.
    pub(crate) fn search_score(
        &mut self,
        table: &str,
        index: &str,
        query: &str,
        key: &Key,
    ) -> Result<(Option<f64>, Provenance)> {
        let fresh = self.search_memo.as_ref().is_some_and(|memo| {
            memo.table == table
                && memo.index == index
                && memo.query == query
                && memo.control == self.control
                && memo.records.ptr_eq(&self.working.records)
        });
        if !fresh {
            self.search_memo = None;
            let results = self.search(table, index, query, usize::MAX)?;
            let mut scores = BTreeMap::new();
            for hit in &results.hits {
                scores.insert(encode_key(&hit.key)?, hit.score);
            }
            self.search_memo = Some(SearchMemo {
                table: table.into(),
                index: index.into(),
                query: query.into(),
                records: self.working.records.clone(),
                control: self.control,
                scores,
                provenance: results.provenance,
            });
        }
        let memo = self.search_memo.as_ref().ok_or(Error::Corruption)?;
        let score = encode_key(key)
            .ok()
            .and_then(|key| memo.scores.get(&key).copied());
        Ok((score, memo.provenance))
    }

    #[allow(clippy::too_many_arguments)]
    fn search_inner(
        &mut self,
        table: &str,
        index: &str,
        query: &str,
        limit: usize,
        force_reference: bool,
        narrow: &[SearchFilter],
        settings: bool,
        rows: bool,
    ) -> Result<(SearchResults, bool)> {
        self.search_inner_ordered(
            table,
            index,
            query,
            limit,
            force_reference,
            narrow,
            settings,
            rows,
            usize::MAX,
            None,
        )
    }
    /// `search_inner` where only the first `ordered` hits need to be in score order; the
    /// rest may come in any order. Other paths order every hit, which also satisfies it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn search_inner_ordered(
        &mut self,
        table: &str,
        index: &str,
        query: &str,
        limit: usize,
        force_reference: bool,
        narrow: &[SearchFilter],
        settings: bool,
        rows: bool,
        ordered: usize,
        count: Option<(&[usize], usize)>,
    ) -> Result<(SearchResults, bool)> {
        // Read authority first: a caller without it learns nothing about index names.
        let t = self.readable_table(table)?;
        let i = t
            .search
            .iter()
            .find(|i| i.name == index)
            .cloned()
            .ok_or(Error::NotFound)?;
        self.check_search_fields(&t, &i)?;
        let policy = self.policy(table, false)?;
        let parsed = SearchQuery::parse(&i, query, settings)?
            .analyze(&i)
            .ok_or_else(|| Error::Validation("query has no searchable terms".into()))?;
        // Postings and maintained statistics describe every stored row of the tenant. They
        // are exact only for a caller who sees every row unmodified; a row condition, a
        // masked JSON path or a hidden key column keeps the scan over the authorized subset.
        let whole_corpus = search::sees_whole_corpus(&t, &policy);
        if whole_corpus
            && !force_reference
            && let Some(results) =
                self.search_merged(&t, &i, &parsed, limit, rows, narrow, ordered, count)?
        {
            return Ok((results, true));
        }
        if whole_corpus
            && !force_reference
            && let Some(mut candidates) = self.search_candidates(&t, &i, &parsed)?
        {
            // Filters never change scoring statistics, which come from whole-corpus
            // postings; they only drop candidates before records are read and scored.
            if let Some(allowed) = self.search_filter_set(&t, narrow)? {
                candidates = candidates.intersection(allowed.into_iter().collect());
            }
            return Ok((
                self.search_postings(&t, &i, &parsed, candidates, limit, rows, narrow, count)?,
                true,
            ));
        }
        Ok((self.search_reference(table, &t, &i, &parsed, limit)?, false))
    }

    /// Record keys whose search-field postings hold a word matching `term`, per field.
    fn search_postings_for(
        &mut self,
        t: &Table,
        i: &SearchIndex,
        field: &str,
        term: &SearchTerm,
    ) -> Result<imbl::OrdSet<Identity>> {
        let base = format!(
            "{}{}:{field}:",
            access_prefix(t, &self.session.tenant, "text"),
            i.name
        );
        let start = format!("{base}{}", term.literal_prefix());
        self.charge(1)?;
        if self.working.totals.impacts_disabled {
            if !self.working.text_postings {
                // Legacy snapshots did not persist text entries. Read one canonical row
                // at a time rather than inventing missing postings or pinning the corpus.
                let records = self.working.records.clone();
                let scope = format!("{}:{field}", i.name);
                let mut found = imbl::OrdSet::new();
                for row in table_rows(&records, t) {
                    let row = row?;
                    self.charge(1)?;
                    if row.tenant == self.session.tenant
                        && row
                            .derived
                            .terms
                            .get(&scope)
                            .is_some_and(|words| term.occurrences(words) > 0)
                    {
                        found.insert(record_key(t, &row.tenant, &row.key)?);
                    }
                }
                return Ok(found);
            }
            let access = self.working.access.clone();
            if term.one_word() {
                let found = access.get(&start)?;
                self.charge(found.len() as u64)?;
                return Ok(found);
            }
            // `base` ends in ':': ';' bounds its whole field dictionary, including Unicode.
            let end = format!("{};", &base[..base.len() - 1]);
            let mut found = imbl::OrdSet::new();
            for entry in access.range(&start, &end) {
                let (entry, records) = entry?;
                if !entry.starts_with(&start) {
                    break;
                }
                self.charge(1)?;
                if term.matches(&entry[base.len()..]) {
                    self.charge(records.len() as u64)?;
                    found.extend(records);
                }
            }
            return Ok(found);
        }
        if term.one_word() {
            return Ok(self
                .working
                .totals
                .impacts
                .get(start.as_str())
                .map(|records| records.keys().cloned().collect())
                .unwrap_or_default());
        }
        // Every other kind reads the field's term dictionary from the literal prefix on and
        // keeps the words the term matches; the read is charged per dictionary entry.
        let mut found = imbl::OrdSet::new();
        let mut entries = 0u64;
        for (entry, records) in self
            .working
            .totals
            .impacts
            .range(Identity::from(start.as_str())..)
        {
            if !entry.starts_with(&start) {
                break;
            }
            entries += 1;
            if term.matches(&entry[base.len()..]) {
                found.extend(records.keys().cloned());
            }
        }
        self.charge(entries)?;
        Ok(found)
    }

    /// A superset of the matching records from postings alone, or `None` when the query
    /// needs the whole corpus (a negation not narrowed by a conjunction).
    fn search_candidates(
        &mut self,
        t: &Table,
        i: &SearchIndex,
        query: &SearchQuery,
    ) -> Result<Option<imbl::OrdSet<Identity>>> {
        let fields = |scope: &Option<String>| -> Vec<String> {
            i.fields
                .keys()
                .filter(|f| scope.as_ref().is_none_or(|s| s == *f))
                .cloned()
                .collect()
        };
        Ok(match query {
            SearchQuery::Term(term) => {
                let mut found = imbl::OrdSet::new();
                for field in fields(&term.field) {
                    found = found.union(self.search_postings_for(t, i, &field, term)?);
                }
                Some(found)
            }
            SearchQuery::Phrase { field, words, .. } => {
                // All significant words must occur within the same field. Intersect their
                // postings first; positions (including stop-word gaps/slop) are still checked.
                let mut found = imbl::OrdSet::new();
                for scope in fields(field) {
                    let mut all = Vec::new();
                    for word in words.iter().filter(|w| !i.stop_words.contains(*w)) {
                        let term = SearchTerm::exact(field.clone(), word.clone());
                        all.push(self.search_postings_for(t, i, &scope, &term)?);
                    }
                    all.sort_by_key(|set| set.len());
                    let mut all = all.into_iter();
                    if let Some(mut held) = all.next() {
                        for next in all {
                            held = held.intersection(next);
                        }
                        found = found.union(held);
                    }
                }
                Some(found)
            }
            SearchQuery::And(a, b) => {
                match (
                    self.search_candidates(t, i, a)?,
                    self.search_candidates(t, i, b)?,
                ) {
                    (Some(a), Some(b)) => Some(a.intersection(b)),
                    (Some(found), None) | (None, Some(found)) => Some(found),
                    (None, None) => None,
                }
            }
            SearchQuery::Or(a, b) => {
                match (
                    self.search_candidates(t, i, a)?,
                    self.search_candidates(t, i, b)?,
                ) {
                    (Some(a), Some(b)) => Some(a.union(b)),
                    _ => None,
                }
            }
            SearchQuery::Not(_) => None,
        })
    }

    /// Terms joined by AND and OR, answered by merging their postings in record order. A
    /// posting carries the word's occurrences and the field's length, so a match is scored
    /// without reading its record; only the hits returned are read. `None` leaves the query
    /// to `search_postings`: a phrase or a negation needs each candidate's word positions.
    ///
    /// Scores are the reference scan's, term for term: the same statistics, the same
    /// expression, and contributions added in the same field-then-term order.
    #[allow(clippy::too_many_arguments)]
    fn search_merged(
        &mut self,
        t: &Table,
        i: &SearchIndex,
        parsed: &SearchQuery,
        limit: usize,
        rows: bool,
        narrow: &[SearchFilter],
        ordered: usize,
        count: Option<(&[usize], usize)>,
    ) -> Result<Option<SearchResults>> {
        #[cfg(test)]
        let profile = std::env::var_os("UDB_PROFILE_SEARCH").map(|_| Instant::now());
        #[cfg(test)]
        let profile_step = |stage: &str, count: usize| {
            if let Some(start) = profile {
                eprintln!(
                    "search_phase {stage} {} {count}",
                    start.elapsed().as_nanos()
                );
            }
        };
        let terms = parsed.terms();
        if self.working.totals.impacts_disabled || !parsed.mergeable() || terms.len() > 64 {
            return Ok(None);
        }
        // Postings say which words a record holds, not where: a phrase is confirmed against
        // the record's word positions, which the posting already points to.
        let mut confirm = !parsed.postings_are_exact();
        self.charge(1)?;
        self.read_tables.insert(t.name.clone());
        // Filters an ordered index answers narrow the matches without touching their rows;
        // the request checks every filter again on the matches it keeps. Both the set and
        // every posting are in identity order, so each stream keeps only allowed records as
        // it is built, walking the set alongside; scoring statistics still count every one.
        // A stream looks up each allowed record only when they are under a sixteenth of its
        // postings, and otherwise walks every posting; an equality filter holding more than
        // that for the largest one-word term is checked on each posting by facet code instead,
        // so its index is not read. Other terms give no size, and keep every filter's index.
        let text = access_prefix(t, &self.session.tenant, "text");
        let most = terms
            .iter()
            .filter(|term| term.one_word())
            .flat_map(|term| {
                let text = &text;
                i.fields
                    .keys()
                    .filter(|field| term.field.as_ref().is_none_or(|f| f == *field))
                    .map(move |field| format!("{text}{}:{field}:{}", i.name, term.literal_prefix()))
            })
            .map(|entry| {
                self.working
                    .totals
                    .impacts
                    .get(entry.as_str())
                    .map_or(0, |records| records.len())
            })
            .max()
            .map_or(usize::MAX, |largest| largest / 16);
        let (allowed, answered, coded) = self.search_filter_answer(t, narrow, most)?;
        #[cfg(test)]
        profile_step("filters", allowed.as_ref().map_or(0, Vec::len));
        let width = t.columns.len();
        let passes = |record: &StoredRow| -> Result<bool> {
            if coded.is_empty() {
                return Ok(true);
            }
            passes_codes(width, &coded, record)
        };
        // Counting facets here skips the request's second filter check, so it needs the set to
        // be exact: every filter answered by an index. Otherwise every match goes back.
        if count.is_some() && answered < narrow.len() {
            return Ok(None);
        }
        // A filter no index answers drops matches after this returns, so a page cut from the
        // leading hits would reach unordered ones: then every hit is ordered.
        let ordered = if answered < narrow.len() {
            usize::MAX
        } else {
            ordered
        };
        // When counting, only the page is kept; every match is counted as it arrives.
        let (limit, mut tallies) = match count {
            Some((columns, page)) => (page, Some(vec![CodeTally::default(); columns.len()])),
            None => (limit, None),
        };
        // Every match holds each required term, so the records of its rarest one-word term
        // bound the matches. With the filters' set, they are the only records a stream keeps:
        // a phrase or AND with a word in most documents no longer copies that word's postings.
        // Scoring statistics still count every posting.
        let phrase = self.search_phrase_candidates(t, i, parsed)?;
        let required = parsed.required(i, &mut 0);
        let mut rarest: Option<(usize, Vec<String>)> = None;
        if phrase.is_none() && terms.len() > 1 {
            for (position, term) in terms.iter().enumerate() {
                if required >> position & 1 == 0 || !term.one_word() {
                    continue;
                }
                let entries: Vec<String> = i
                    .fields
                    .keys()
                    .filter(|field| term.field.as_ref().is_none_or(|f| f == *field))
                    .map(|field| format!("{text}{}:{field}:{}", i.name, term.literal_prefix()))
                    .collect();
                self.charge(entries.len() as u64)?;
                let size = entries
                    .iter()
                    .filter_map(|entry| self.working.totals.impacts.get(entry.as_str()))
                    .map(|records| records.len())
                    .sum::<usize>();
                if rarest.as_ref().is_none_or(|(least, _)| size < *least) {
                    rarest = Some((size, entries));
                }
            }
        }
        let mut keep: Option<Vec<Identity>> = allowed;
        if let Some(mut bound) = phrase {
            if let Some(allowed) = &keep {
                let mut allows = ascending_member(allowed);
                bound.retain(|key| allows(key));
            }
            keep = Some(bound);
            confirm = false;
        } else if let Some((size, entries)) = rarest {
            self.charge(size as u64)?;
            let mut bound: Vec<Identity> = Vec::with_capacity(size);
            for entry in &entries {
                if let Some(records) = self.working.totals.impacts.get(entry.as_str()) {
                    bound.extend(records.keys().cloned());
                }
            }
            #[cfg(test)]
            profile_step("bound_copied", bound.len());
            bound.sort_unstable();
            bound.dedup();
            #[cfg(test)]
            profile_step("bound_ordered", bound.len());
            #[cfg(test)]
            profile_step("bound_words", bound.len());
            if let Some(allowed) = &keep {
                let mut allows = ascending_member(allowed);
                bound.retain(|key| allows(key));
            }
            keep = Some(bound);
        }
        #[cfg(test)]
        profile_step("candidates", keep.as_ref().map_or(0, Vec::len));
        let stats = format!("{}:{}:", t.id, hex(self.session.tenant.as_bytes()));
        let n = self
            .working
            .text_stats
            .get(format!("{stats}n").as_str())
            .copied()
            .unwrap_or(0) as f64;
        // One stream per field and term: the records holding a matching word of that field,
        // in identity order, each with its share of the score.
        let mut streams: Vec<(usize, usize, Vec<Share>)> = Vec::new();
        for (field_number, (field, weight)) in i.fields.iter().enumerate() {
            let scope = format!("{}:{field}", i.name);
            let total_length = self
                .working
                .text_stats
                .get(format!("{stats}l:{scope}").as_str())
                .copied()
                .unwrap_or(0) as f64;
            let average = total_length / n.max(1.0);
            let base = format!("{}{scope}:", access_prefix(t, &self.session.tenant, "text"));
            for (position, term) in terms.iter().enumerate() {
                if term.field.as_ref().is_some_and(|f| f != field) {
                    continue;
                }
                // Occurrences summed over every word of the field the term matches.
                let start = format!("{base}{}", term.literal_prefix());
                self.charge(1)?;
                let mut held: Vec<(Identity, Impact)> = Vec::new();
                // A shared handle (O(1)), so postings are read while work is charged.
                let impacts = self.working.totals.impacts.clone();
                let df;
                if term.one_word() {
                    if let Some(records) = impacts.get(start.as_str()) {
                        match keep.as_deref() {
                            // Far fewer kept records than postings: each is looked up.
                            Some(keep) if keep.len() < records.len() / 16 => {
                                self.charge(keep.len() as u64)?;
                                for key in keep {
                                    if let Some(found) = records.get(key)
                                        && passes(&found.record)?
                                    {
                                        held.push((key.clone(), found.clone()));
                                    }
                                }
                            }
                            keep => {
                                self.charge(records.len() as u64)?;
                                let mut allows = keep.map(ascending_member);
                                for (key, found) in records.iter() {
                                    if allows.as_mut().is_none_or(|allows| allows(key))
                                        && passes(&found.record)?
                                    {
                                        held.push((key.clone(), found.clone()));
                                    }
                                }
                            }
                        }
                        df = records.len();
                    } else {
                        df = 0;
                    }
                } else {
                    let mut entries = 0u64;
                    let mut words = 0usize;
                    for (entry, records) in impacts.range(Identity::from(start.as_str())..) {
                        if !entry.starts_with(&start) {
                            break;
                        }
                        entries += 1;
                        if term.matches(&entry[base.len()..]) {
                            words += 1;
                            // Charged before copying, so a pattern matching many words stops at
                            // the work limit instead of buffering their postings.
                            self.charge(records.len() as u64)?;
                            held.extend(
                                records
                                    .iter()
                                    .map(|(key, held)| (key.clone(), held.clone())),
                            );
                        }
                    }
                    self.charge(entries)?;
                    if words > 1 {
                        held.sort_by(|a, b| a.0.cmp(&b.0));
                        held.dedup_by(|next, kept| {
                            let same = next.0 == kept.0;
                            if same {
                                kept.1.packed = impact(
                                    (kept.1.packed >> 32) as usize + (next.1.packed >> 32) as usize,
                                    kept.1.packed as u32 as usize,
                                );
                            }
                            same
                        });
                    }
                    df = held.len();
                    if let Some(keep) = &keep {
                        let mut allows = ascending_member(keep);
                        held.retain(|(key, _)| allows(key));
                    }
                    if !coded.is_empty() {
                        let mut kept = Vec::with_capacity(held.len());
                        for (key, found) in held {
                            if passes(&found.record)? {
                                kept.push((key, found));
                            }
                        }
                        held = kept;
                    }
                }
                let df = df as f64;
                let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
                let scored = held
                    .into_iter()
                    .map(|(key, held)| {
                        let frequency = (held.packed >> 32) as f64;
                        let length = held.packed as u32 as f64;
                        let share = term.boost
                            * (weight * idf * (frequency * (i.k1 + 1.0))
                                / (frequency
                                    + i.k1 * (1.0 - i.b + i.b * length / average.max(1.0))));
                        (key, share, held.record)
                    })
                    .collect();
                streams.push((field_number, position, scored));
            }
        }
        // Record by record across the streams: which terms it holds decides the match, and
        // the shares it holds add up to its score.
        #[cfg(test)]
        profile_step("streams", streams.iter().map(|(_, _, s)| s.len()).sum());
        let mut cursors = vec![0usize; streams.len()];
        // The terms each field holds: a phrase matches within one field only.
        let mut per_field = vec![0u64; i.fields.len()];
        // Matches arrive in identity order, the tie order of equal scores, so a match is
        // numbered as it arrives and the best `limit` are kept without comparing identities:
        // a later match displaces the worst kept one only with a strictly higher score.
        let mut best: std::collections::BinaryHeap<Kept> = std::collections::BinaryHeap::new();
        // When every match is wanted, they are kept in arrival order and sorted once.
        let every = limit == usize::MAX;
        let mut all: Vec<Kept> = Vec::new();
        let mut matched = 0usize;
        loop {
            let mut least: Option<&Identity> = None;
            for ((_, _, stream), cursor) in streams.iter().zip(&cursors) {
                if let Some((key, _, _)) = stream.get(*cursor)
                    && least.is_none_or(|least| key < least)
                {
                    least = Some(key);
                }
            }
            let Some(record) = least.cloned() else {
                break;
            };
            self.charge(1)?;
            let (mut held, mut score) = (0u64, 0.0);
            per_field.fill(0);
            let mut stored = None;
            for ((field, position, stream), cursor) in streams.iter().zip(&mut cursors) {
                if let Some((key, share, row)) = stream.get(*cursor)
                    && (Arc::ptr_eq(key, &record) || *key == record)
                {
                    held |= 1 << position;
                    per_field[*field] |= 1 << position;
                    score += share;
                    stored = Some(row);
                    *cursor += 1;
                }
            }
            let Some(stored) = stored else { continue };
            if !parsed.holds(i, held, &per_field, &mut 0)
                || (confirm && !parsed.matches(i, &stored.derived))
            {
                continue;
            }
            // Every stream holds allowed records only, so this match passes the filters.
            matched += 1;
            if let (Some(tallies), Some((columns, _))) = (&mut tallies, count) {
                // Codes follow column order; a record whose codes do not cover the table's
                // columns is counted from its row.
                let codes = &stored.derived.codes;
                let coded = codes.len() == t.columns.len();
                for (tally, column) in tallies.iter_mut().zip(columns) {
                    tally.add(if coded { codes[*column] } else { 0 }, stored);
                }
            }
            if every {
                all.push(Kept {
                    score,
                    arrival: matched,
                    stored: stored.clone(),
                });
            } else if best.len() < limit {
                best.push(Kept {
                    score,
                    arrival: matched,
                    stored: stored.clone(),
                });
            } else if best.peek().is_some_and(|worst| score > worst.score) {
                best.pop();
                best.push(Kept {
                    score,
                    arrival: matched,
                    stored: stored.clone(),
                });
            }
        }
        #[cfg(test)]
        profile_step("merged", matched);
        // Ascending by `Kept`'s order is best first. A stable sort by score alone keeps
        // equal scores in arrival order, which is the same order.
        let scored = if every {
            let by = |a: &Kept, b: &Kept| a.cmp(b);
            if ordered < all.len() {
                // Only the leading hits are ordered; the rest stay in any order.
                if ordered > 0 {
                    all.select_nth_unstable_by(ordered - 1, by);
                    all[..ordered].sort_unstable_by(by);
                }
            } else {
                all.sort_by(|a, b| b.score.total_cmp(&a.score));
            }
            all
        } else {
            best.into_sorted_vec()
        };
        let mut provenance = t.storage.provenance();
        let mut hits = Vec::with_capacity(scored.len());
        for Kept { score, stored, .. } in scored {
            self.charge(1)?;
            if !rows {
                hits.push(SearchHit {
                    key: stored.key.clone(),
                    row: LabeledRow::default(),
                    score,
                    stored: Some(stored),
                });
                continue;
            }
            let row = self
                .authorized(t, &stored, false)?
                .ok_or(Error::Corruption)?;
            provenance = provenance.union(row.provenance);
            hits.push(SearchHit {
                key: stored.key.clone(),
                row,
                score,
                stored: None,
            });
        }
        #[cfg(test)]
        profile_step("page", hits.len());
        Ok(Some(SearchResults {
            hits,
            provenance: provenance.union(self.control),
            matched,
            counted: tallies,
        }))
    }

    /// Exact phrase matches from short-field position masks. Long fields retain the full
    /// canonical matcher; no truncated mask can rule a row out.
    fn search_phrase_candidates(
        &mut self,
        t: &Table,
        i: &SearchIndex,
        parsed: &SearchQuery,
    ) -> Result<Option<Vec<Identity>>> {
        let SearchQuery::Phrase {
            field, words, slop, ..
        } = parsed
        else {
            return Ok(None);
        };
        let words: Vec<_> = words
            .iter()
            .enumerate()
            .filter(|(_, w)| !i.stop_words.contains(*w))
            .collect();
        let impacts = self.working.totals.impacts.clone();
        let mut found = Vec::new();
        let prefix = access_prefix(t, &self.session.tenant, "text");
        for scope in i
            .fields
            .keys()
            .filter(|f| field.as_ref().is_none_or(|field| field == *f))
        {
            let postings: Option<Vec<_>> = words
                .iter()
                .map(|(offset, word)| {
                    impacts
                        .get(format!("{prefix}{}:{scope}:{word}", i.name).as_str())
                        .map(|p| (*offset, p))
                })
                .collect();
            let Some(postings) = postings else { continue };
            let Some((_, base)) = postings.iter().min_by_key(|(_, p)| p.len()) else {
                continue;
            };
            let work = postings
                .iter()
                .filter(|(_, p)| base.len() >= p.len() / 16)
                .map(|(_, p)| p.len())
                .sum::<usize>();
            self.charge(work as u64)?;
            let mut cursors: Vec<_> = postings.iter().map(|(_, p)| p.iter().peekable()).collect();
            let mut masks = vec![(0usize, 0u128); postings.len()];
            for (key, owner) in base.iter() {
                self.charge(postings.len() as u64)?;
                let mut complete = true;
                for (((offset, posting), cursor), slot) in
                    postings.iter().zip(&mut cursors).zip(&mut masks)
                {
                    let held = if std::ptr::eq(*base, *posting) {
                        Some(owner)
                    } else if base.len() < posting.len() / 16 {
                        posting.get(key)
                    } else {
                        while cursor.peek().is_some_and(|(held, _)| *held < key) {
                            cursor.next();
                        }
                        cursor
                            .peek()
                            .and_then(|(held, impact)| (*held == key).then_some(*impact))
                    };
                    let Some(held) = held else {
                        complete = false;
                        break;
                    };
                    *slot = (*offset, held.positions);
                }
                if complete
                    && if owner.packed as u32 <= 128 {
                        phrase_masks_match(&masks, *slop)
                    } else {
                        parsed.matches(i, &owner.record.derived)
                    }
                {
                    found.push(key.clone());
                }
            }
        }
        self.charge(found.len() as u64)?;
        found.sort();
        found.dedup();
        Ok(Some(found))
    }

    /// Search over postings for a caller who sees the whole tenant corpus. Candidates are
    /// confirmed with the same matcher and scored with the same formula as the reference
    /// scan; document frequencies come from posting sizes and lengths from `text_stats`.
    #[allow(clippy::too_many_arguments)]
    fn search_postings(
        &mut self,
        t: &Table,
        i: &SearchIndex,
        parsed: &SearchQuery,
        candidates: imbl::OrdSet<Identity>,
        limit: usize,
        rows: bool,
        narrow: &[SearchFilter],
        count: Option<(&[usize], usize)>,
    ) -> Result<SearchResults> {
        self.charge(1)?;
        self.read_tables.insert(t.name.clone());
        // Terms joined by AND and OR are answered exactly by posting-set algebra; only a
        // phrase or a negation leaves candidates that the matcher still has to confirm.
        let confirm = !parsed.postings_are_exact();
        let stats = format!("{}:{}:", t.id, hex(self.session.tenant.as_bytes()));
        let n = self
            .working
            .text_stats
            .get(format!("{stats}n").as_str())
            .copied()
            .unwrap_or(0) as f64;
        let terms = parsed.terms();
        let mut statistics = Vec::new();
        if !candidates.is_empty() {
            for (field, weight) in &i.fields {
                let scope = format!("{}:{field}", i.name);
                let total_length = self
                    .working
                    .text_stats
                    .get(format!("{stats}l:{scope}").as_str())
                    .copied()
                    .unwrap_or(0) as f64;
                let mut idfs = Vec::new();
                for term in terms
                    .iter()
                    .filter(|term| term.field.as_ref().is_none_or(|f| f == field))
                {
                    let df = self.search_postings_for(t, i, field, term)?.len() as f64;
                    idfs.push((term, (1.0 + (n - df + 0.5) / (df + 0.5)).ln()));
                }
                statistics.push((scope, *weight, total_length / n.max(1.0), idfs));
            }
        }
        let (limit, mut tallies) = match count {
            Some((columns, page)) => (page, Some(vec![CodeTally::default(); columns.len()])),
            None => (limit, None),
        };
        let mut best = std::collections::BinaryHeap::<Kept>::new();
        let mut all = Vec::new();
        let mut matched = 0;
        for identity in &candidates {
            self.charge(1)?;
            let stored = self
                .working
                .records
                .get(identity)?
                .ok_or(Error::Corruption)?;
            if confirm && !parsed.matches(i, &stored.derived) {
                continue;
            }
            let mut passes = true;
            for filter in narrow {
                passes &=
                    filter.accepts_value(stored.row.get(filter.field()).unwrap_or(&Value::Null))?;
            }
            if !passes {
                continue;
            }
            matched += 1;
            let stored = if count.is_some() {
                coded(t, stored)
            } else {
                stored
            };
            if let (Some(tallies), Some((columns, _))) = (&mut tallies, count) {
                for (tally, column) in tallies.iter_mut().zip(columns) {
                    tally.add(stored.derived.codes[*column], &stored);
                }
            }
            let derived = &stored.derived;
            let mut score = 0.0;
            for (scope, weight, avg, terms) in &statistics {
                let length = *derived.lengths.get(scope).unwrap_or(&0) as f64;
                for (term, idf) in terms {
                    let frequency = derived
                        .terms
                        .get(scope)
                        .map_or(0, |postings| term.occurrences(postings))
                        as f64;
                    if frequency == 0.0 {
                        continue;
                    }
                    score += term.boost
                        * (weight * idf * (frequency * (i.k1 + 1.0))
                            / (frequency + i.k1 * (1.0 - i.b + i.b * length / avg.max(1.0))));
                }
            }
            // Identity-order traversal gives the same tie order as the merged path. Keep
            // only the page unless the caller explicitly needs all matches (sort/distinct).
            if limit == usize::MAX {
                all.push(Kept {
                    score,
                    arrival: matched,
                    stored,
                });
            } else if best.len() < limit {
                best.push(Kept {
                    score,
                    arrival: matched,
                    stored,
                });
            } else if best.peek().is_some_and(|worst| score > worst.score) {
                best.pop();
                best.push(Kept {
                    score,
                    arrival: matched,
                    stored,
                });
            }
        }
        let scored = if limit == usize::MAX {
            all.sort();
            all
        } else {
            best.into_sorted_vec()
        };
        let mut provenance = t.storage.provenance();
        let mut hits = Vec::with_capacity(scored.len());
        for Kept { score, stored, .. } in scored {
            self.charge(1)?;
            if !rows {
                // This caller sees every row unmodified, so a column it may read has the
                // stored value; the row itself is built only if the hit reaches the page.
                hits.push(SearchHit {
                    key: stored.key.clone(),
                    row: LabeledRow::default(),
                    score,
                    stored: Some(stored),
                });
                continue;
            }
            let row = self
                .authorized(t, &stored, false)?
                .ok_or(Error::Corruption)?;
            provenance = provenance.union(row.provenance);
            hits.push(SearchHit {
                key: stored.key.clone(),
                row,
                score,
                stored: None,
            });
        }
        Ok(SearchResults {
            hits,
            provenance: provenance.union(self.control),
            matched,
            counted: tallies,
        })
    }

    /// The exhaustive reference: scan the authorized rows, match and score each one.
    fn search_reference(
        &mut self,
        table: &str,
        t: &Table,
        i: &SearchIndex,
        parsed: &SearchQuery,
        limit: usize,
    ) -> Result<SearchResults> {
        let relation = self.scan(table)?;
        let mut docs = Vec::new();
        for row in relation.rows {
            let key = t.key(&row.values())?;
            let k = record_key(t, &self.session.tenant, &key)?;
            let stored = self.working.records.get(&k)?.ok_or(Error::Corruption)?;
            docs.push((key, row, stored.clone()));
        }
        let terms = parsed.terms();
        let mut hits = Vec::new();
        let n = docs.len() as f64;
        let mut matching = Vec::new();
        for (position, (_, _, stored)) in docs.iter().enumerate() {
            self.charge(1)?;
            if parsed.matches(i, &stored.derived) {
                matching.push(position);
            }
        }
        // Statistics belong to this authorized snapshot corpus, never to the whole tenant.
        let mut statistics = Vec::new();
        if !matching.is_empty() {
            for (field, weight) in &i.fields {
                let scope = format!("{}:{field}", i.name);
                let mut total_length = 0.0;
                let field_terms: Vec<_> = terms
                    .iter()
                    .filter(|term| term.field.as_ref().is_none_or(|f| f == field))
                    .collect();
                let mut frequencies = vec![0usize; field_terms.len()];
                for (_, _, stored) in &docs {
                    self.charge(1)?;
                    total_length += stored.derived.lengths.get(&scope).copied().unwrap_or(0) as f64;
                    if let Some(posting) = stored.derived.terms.get(&scope) {
                        for (term, frequency) in field_terms.iter().zip(&mut frequencies) {
                            self.charge(posting.len() as u64)?;
                            if posting.keys().any(|word| term.matches(word)) {
                                *frequency += 1;
                            }
                        }
                    }
                }
                let idfs: Vec<_> = field_terms
                    .into_iter()
                    .zip(frequencies)
                    .map(|(term, df)| {
                        let df = df as f64;
                        (term, (1.0 + (n - df + 0.5) / (df + 0.5)).ln())
                    })
                    .collect();
                statistics.push((scope, *weight, total_length / n.max(1.0), idfs));
            }
        }
        for position in matching {
            self.charge(1)?;
            let (key, row, stored) = &docs[position];
            let derived = &stored.derived;
            let mut score = 0.0;
            for (scope, weight, avg, terms) in &statistics {
                let length = *derived.lengths.get(scope).unwrap_or(&0) as f64;
                for (term, idf) in terms {
                    let frequency = derived.terms.get(scope).map_or(0, |p| {
                        p.iter()
                            .filter(|(w, _)| term.matches(w))
                            .map(|(_, v)| v.len())
                            .sum::<usize>()
                    }) as f64;
                    if frequency == 0.0 {
                        continue;
                    }
                    score += term.boost
                        * (weight * idf * (frequency * (i.k1 + 1.0))
                            / (frequency + i.k1 * (1.0 - i.b + i.b * length / avg.max(1.0))));
                }
            }
            hits.push(SearchHit {
                key: key.clone(),
                row: row.clone(),
                score,
                stored: None,
            });
        }
        hits.sort_by(|a, b| {
            b.score.total_cmp(&a.score).then_with(|| {
                encode_key(&a.key)
                    .unwrap_or_default()
                    .cmp(&encode_key(&b.key).unwrap_or_default())
            })
        });
        let matched = hits.len();
        hits.truncate(limit);
        Ok(SearchResults {
            hits,
            provenance: relation.provenance,
            matched,
            counted: None,
        })
    }
    fn traverse_inner(
        &mut self,
        edge_table: &str,
        start: &Key,
        max_hops: usize,
        inbound: bool,
    ) -> Result<Relation> {
        if max_hops > 8 {
            return Err(Error::ResourceLimit("graph hops".into()));
        }
        let t = self.table(edge_table)?;
        let e = t
            .edge
            .clone()
            .ok_or_else(|| Error::Validation("edge table required".into()))?;
        let edges = self.scan(edge_table)?;
        let from = if inbound { &e.to_table } else { &e.from_table };
        let to = if inbound { &e.from_table } else { &e.to_table };
        let from_cols = if inbound {
            &e.to_columns
        } else {
            &e.from_columns
        };
        let to_cols = if inbound {
            &e.from_columns
        } else {
            &e.to_columns
        };
        if self.get(from, start)?.is_none() {
            return Ok(Relation {
                rows: vec![],
                provenance: edges
                    .provenance
                    .union(self.table(from)?.storage.provenance()),
            });
        }
        let mut queue = VecDeque::from([(start.clone(), 0usize)]);
        let mut visited = BTreeSet::from([(from.clone(), encode_key(start)?)]);
        let mut rows = Vec::new();
        let mut work = 0;
        let mut adjacency = BTreeMap::<Vec<u8>, Vec<usize>>::new();
        let mut scratch = 0usize;
        if max_hops > 0 {
            for (index, edge) in edges.rows.iter().enumerate() {
                self.charge(1)?;
                let key = from_cols
                    .iter()
                    .map(|column| {
                        edge.fields
                            .get(column)
                            .map(|value| value.value().clone())
                            .ok_or(Error::Denied)
                    })
                    .collect::<Result<Vec<_>>>()?;
                if (max_hops == 1 || from != to) && key != *start {
                    continue;
                }
                let encoded = encode_key(&key)?;
                scratch = scratch.saturating_add(encoded.len()).saturating_add(128);
                if scratch > self.database.limits.transaction_bytes {
                    return Err(Error::ResourceLimit("graph adjacency memory".into()));
                }
                adjacency.entry(encoded).or_default().push(index);
            }
        }
        while let Some((vertex, depth)) = queue.pop_front() {
            if depth >= max_hops {
                continue;
            }
            let encoded = encode_key(&vertex)?;
            for index in adjacency.get(&encoded).into_iter().flatten() {
                let edge = &edges.rows[*index];
                self.charge(1)?;
                work += 1;
                if work > self.database.limits.graph_expansions {
                    return Err(Error::ResourceLimit("graph expansions".into()));
                }
                let vals = edge.values();
                let a = from_cols
                    .iter()
                    .map(|c| vals.get(c).cloned().ok_or(Error::Denied))
                    .collect::<Result<Vec<_>>>()?;
                if a != vertex {
                    continue;
                }
                let b = to_cols
                    .iter()
                    .map(|c| vals.get(c).cloned().ok_or(Error::Denied))
                    .collect::<Result<Vec<_>>>()?;
                if let Some(row) = self.get(to, &b)?
                    && visited.insert((to.clone(), encode_key(&b)?))
                {
                    let mut row = row;
                    row.fields.insert(
                        "__edge_id".into(),
                        Datum::derived(Value::Array(t.key(&vals)?), [edges.provenance]),
                    );
                    scratch = scratch
                        .saturating_add(crate::model::estimate_row(&row.values()))
                        .saturating_add(encode_key(&b)?.len())
                        .saturating_add(128);
                    if scratch > self.database.limits.transaction_bytes
                        || rows.len() >= self.database.limits.rows
                    {
                        return Err(Error::ResourceLimit("graph result memory/rows".into()));
                    }
                    rows.push(row);
                    if from == to {
                        queue.push_back((b, depth + 1));
                    }
                }
            }
        }
        Ok(Relation {
            rows,
            provenance: edges.provenance.union(self.table(to)?.storage.provenance()),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TermKind {
    Exact,
    Prefix,
    /// `*` matches any run of characters and `?` exactly one.
    Wildcard,
    /// Within this many single-character edits.
    Fuzzy(u8),
}
#[derive(Clone)]
struct SearchTerm {
    field: Option<String>,
    word: String,
    kind: TermKind,
    /// Multiplies this term's share of the score.
    boost: f64,
    /// Also matches any indexed word starting with this, from an index's prefix setting.
    prefix: Option<String>,
    /// Which word of the query this term stands for; synonyms and per-field splits of one
    /// word share it. Ranking rules count per slot.
    slot: usize,
}
impl SearchTerm {
    fn exact(field: Option<String>, word: String) -> Self {
        Self {
            field,
            word,
            kind: TermKind::Exact,
            boost: 1.0,
            prefix: None,
            slot: 0,
        }
    }
    /// Whether a document's words in one field include a match, and how often they occur.
    /// An exact word is one lookup; every other kind compares each distinct word.
    fn one_word(&self) -> bool {
        self.kind == TermKind::Exact && self.prefix.is_none()
    }
    fn found_in(&self, postings: &BTreeMap<String, Vec<usize>>) -> bool {
        if self.one_word() {
            postings.contains_key(self.word.as_str())
        } else {
            postings.keys().any(|word| self.matches(word))
        }
    }
    fn occurrences(&self, postings: &BTreeMap<String, Vec<usize>>) -> usize {
        if self.one_word() {
            postings.get(self.word.as_str()).map_or(0, Vec::len)
        } else {
            postings
                .iter()
                .filter(|(word, _)| self.matches(word))
                .map(|(_, positions)| positions.len())
                .sum()
        }
    }
    fn matches(&self, word: &str) -> bool {
        (match self.kind {
            TermKind::Exact => word == self.word,
            TermKind::Prefix => word.starts_with(&self.word),
            TermKind::Wildcard => search::wildcard_matches(&self.word, word),
            TermKind::Fuzzy(distance) => search::within_edits(&self.word, word, distance),
        }) || self
            .prefix
            .as_ref()
            .is_some_and(|prefix| word.starts_with(prefix))
    }
    /// The literal start every matching word shares, to narrow the dictionary read.
    fn literal_prefix(&self) -> &str {
        let own = match self.kind {
            TermKind::Exact | TermKind::Prefix => &self.word,
            TermKind::Wildcard => {
                let end = self.word.find(['*', '?']).unwrap_or(self.word.len());
                &self.word[..end]
            }
            // ponytail: a tolerant term reads the field's whole dictionary. Narrow by
            // first letter or an n-gram dictionary when that read shows up in profiles.
            TermKind::Fuzzy(_) => "",
        };
        match &self.prefix {
            None => own,
            Some(prefix) => {
                let shared = own
                    .char_indices()
                    .zip(prefix.chars())
                    .find(|((_, a), b)| a != b)
                    .map_or(own.len().min(prefix.len()), |((at, _), _)| at);
                &own[..shared]
            }
        }
    }
}
enum SearchQuery {
    Term(SearchTerm),
    Phrase {
        field: Option<String>,
        words: Vec<String>,
        /// Slot of the first word; each following word takes the next.
        slot: usize,
        /// Extra positions the words may be spread over, in phrase order.
        slop: usize,
    },
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Not(Box<Self>),
}
/// The indexed words of one document in each field of `index` (limited to `field` when
/// given), without building a scope name per document.
fn field_postings<'a>(
    index: &'a SearchIndex,
    d: &'a Derived,
    field: Option<&'a str>,
) -> impl Iterator<Item = &'a BTreeMap<String, Vec<usize>>> + 'a {
    d.terms.iter().filter_map(move |(scope, postings)| {
        let name = scope.strip_prefix(index.name.as_str())?.strip_prefix(':')?;
        (index.fields.contains_key(name) && field.is_none_or(|field| field == name))
            .then_some(postings)
    })
}

/// Membership in sorted `keys` for keys asked in ascending order, walking them once.
fn ascending_member(keys: &[Identity]) -> impl FnMut(&Identity) -> bool + '_ {
    let mut at = 0;
    move |key| {
        while keys.get(at).is_some_and(|held| held < key) {
            at += 1;
        }
        keys.get(at) == Some(key)
    }
}

/// Exact short-field phrase positions, with original word offsets retaining stop-word gaps.
fn phrase_masks_match(words: &[(usize, u128)], slop: usize) -> bool {
    let Some(&(first, mut starts)) = words.first() else {
        return false;
    };
    if slop == 0 {
        for &(offset, mask) in &words[1..] {
            let gap = offset - first;
            if gap >= 128 {
                return false;
            }
            starts &= mask >> gap;
        }
        return starts != 0;
    }
    while starts != 0 {
        let start = starts.trailing_zeros() as usize;
        starts &= starts - 1;
        let (mut at, mut previous) = (start, first);
        if words[1..].iter().all(|&(offset, mask)| {
            let minimum = at + offset - previous;
            if minimum >= 128 {
                return false;
            }
            let available = mask >> minimum;
            if available == 0 {
                return false;
            }
            at = minimum + available.trailing_zeros() as usize;
            previous = offset;
            at - start <= offset - first + slop
        }) {
            return true;
        }
    }
    false
}

impl SearchQuery {
    /// Whether a record holding the terms set in `held` matches. Bit `n` is the query's
    /// `n`th term in the order `terms` lists them; `next` walks that order.
    /// For a phrase, that every one of its indexed words is held in one field of the record,
    /// `per_field` giving the terms each field holds: necessary, and confirmed against
    /// positions by `matches`.
    fn holds(&self, index: &SearchIndex, held: u64, per_field: &[u64], next: &mut usize) -> bool {
        match self {
            Self::Term(_) => {
                *next += 1;
                held >> (*next - 1) & 1 == 1
            }
            Self::Phrase { words, .. } => {
                let mut wanted = 0u64;
                for word in words {
                    *next += 1;
                    if !index.stop_words.contains(word) {
                        wanted |= 1 << (*next - 1);
                    }
                }
                wanted != 0 && per_field.iter().any(|field| field & wanted == wanted)
            }
            // Both sides are always walked so the term numbering stays in step.
            Self::And(a, b) => {
                let (a, b) = (
                    a.holds(index, held, per_field, next),
                    b.holds(index, held, per_field, next),
                );
                a && b
            }
            Self::Or(a, b) => {
                let (a, b) = (
                    a.holds(index, held, per_field, next),
                    b.holds(index, held, per_field, next),
                );
                a || b
            }
            Self::Not(_) => false,
        }
    }
    /// The terms every match holds, numbered as `holds` numbers them: a term, a phrase's
    /// indexed words, both sides of AND; nothing of OR.
    fn required(&self, index: &SearchIndex, next: &mut usize) -> u64 {
        match self {
            Self::Term(_) => {
                *next += 1;
                1 << (*next - 1)
            }
            Self::Phrase { words, .. } => {
                let mut held = 0;
                for word in words {
                    *next += 1;
                    if !index.stop_words.contains(word) {
                        held |= 1 << (*next - 1);
                    }
                }
                held
            }
            Self::And(a, b) => a.required(index, next) | b.required(index, next),
            Self::Or(a, b) => {
                a.required(index, next);
                b.required(index, next);
                0
            }
            Self::Not(_) => 0,
        }
    }
    /// Whether `search_merged` can answer this query: anything but a negation.
    fn mergeable(&self) -> bool {
        match self {
            Self::Term(_) | Self::Phrase { .. } => true,
            Self::And(a, b) | Self::Or(a, b) => a.mergeable() && b.mergeable(),
            Self::Not(_) => false,
        }
    }
    /// Whether `search_candidates` returns exactly the matching records for this query.
    fn postings_are_exact(&self) -> bool {
        match self {
            Self::Term(_) => true,
            Self::And(a, b) | Self::Or(a, b) => a.postings_are_exact() && b.postings_are_exact(),
            Self::Phrase { .. } | Self::Not(_) => false,
        }
    }
    fn analyze(self, index: &SearchIndex) -> Option<Self> {
        match self {
            Self::Term(t) => {
                // A stop word is kept only as the prefix of a word still being typed.
                if index.stop_words.contains(&t.word) && t.prefix.is_none() {
                    None
                } else {
                    Some(Self::Term(t))
                }
            }
            Self::Phrase {
                field,
                words,
                slot,
                slop,
            } => {
                if words.iter().all(|w| index.stop_words.contains(w)) {
                    None
                } else {
                    Some(Self::Phrase {
                        field,
                        words,
                        slot,
                        slop,
                    })
                }
            }
            Self::And(a, b) => match (a.analyze(index), b.analyze(index)) {
                (Some(a), Some(b)) => Some(Self::And(Box::new(a), Box::new(b))),
                (Some(a), None) | (None, Some(a)) => Some(a),
                _ => None,
            },
            Self::Or(a, b) => match (a.analyze(index), b.analyze(index)) {
                (Some(a), Some(b)) => Some(Self::Or(Box::new(a), Box::new(b))),
                (Some(a), None) | (None, Some(a)) => Some(a),
                _ => None,
            },
            Self::Not(q) => q.analyze(index).map(|q| Self::Not(Box::new(q))),
        }
    }
    fn terms(&self) -> Vec<SearchTerm> {
        match self {
            Self::Term(t) => vec![t.clone()],
            Self::Phrase {
                field, words, slot, ..
            } => words
                .iter()
                .enumerate()
                .map(|(offset, w)| SearchTerm {
                    slot: slot + offset,
                    ..SearchTerm::exact(field.clone(), w.clone())
                })
                .collect(),
            Self::And(a, b) | Self::Or(a, b) => [a.terms(), b.terms()].concat(),
            Self::Not(_) => vec![],
        }
    }
    fn matches(&self, index: &SearchIndex, d: &Derived) -> bool {
        match self {
            Self::Term(t) => field_postings(index, d, t.field.as_deref()).any(|p| t.found_in(p)),
            Self::Phrase {
                field, words, slop, ..
            } => {
                let mut significant = words
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| !index.stop_words.contains(*w));
                let Some((first, word)) = significant.next() else {
                    return false;
                };
                field_postings(index, d, field.as_deref()).any(|p| {
                    p.get(word).is_some_and(|positions| {
                        // From each start, every later word takes its earliest position no
                        // nearer than the phrase puts it, which spreads the match least; slop
                        // bounds that spread.
                        positions.iter().any(|start| {
                            let (mut at, mut offset) = (*start, first);
                            significant.clone().all(|(i, w)| {
                                let next = p.get(w).and_then(|ps| {
                                    ps.get(ps.partition_point(|x| *x < at + i - offset))
                                        .copied()
                                });
                                next.is_some_and(|next| {
                                    (at, offset) = (next, i);
                                    at - start <= i - first + slop
                                })
                            })
                        })
                    })
                })
            }
            Self::And(a, b) => a.matches(index, d) && b.matches(index, d),
            Self::Or(a, b) => a.matches(index, d) || b.matches(index, d),
            Self::Not(q) => !q.matches(index, d),
        }
    }
}

impl Transaction {
    pub fn search(
        &mut self,
        table: &str,
        index: &str,
        query: &str,
        limit: usize,
    ) -> Result<SearchResults> {
        let p = self.table(table)?.storage.provenance();
        let result = self
            .search_inner(table, index, query, limit, false, &[], false, true)
            .map(|(results, _)| results);
        if result.is_err() {
            self.observe_control(p);
        }
        result
    }
    pub fn traverse(
        &mut self,
        table: &str,
        start: &Key,
        hops: usize,
        inbound: bool,
    ) -> Result<Relation> {
        let p = self.table(table)?.storage.provenance();
        let result = self.traverse_inner(table, start, hops, inbound);
        if result.is_err() {
            self.observe_control(p);
        }
        result
    }
    pub fn lookup_index(&mut self, table: &str, index: &str, key: &Key) -> Result<Relation> {
        self.lookup_index_projected(table, index, key, None)
    }
    /// `lookup_index` returning only the columns in `fields`, as `lookup_primary_any` does.
    pub fn lookup_index_projected(
        &mut self,
        table: &str,
        index: &str,
        key: &Key,
        fields: Option<&BTreeSet<String>>,
    ) -> Result<Relation> {
        let p = self.table(table)?.storage.provenance();
        let result = self.lookup_index_inner(table, index, key, fields);
        if result.is_err() {
            self.observe_control(p);
        }
        result
    }
    /// Rows whose ordered-index key starts with `prefix` and whose next key column lies
    /// within the bounds (`true` = inclusive). Rows are authorized like a scan and the
    /// whole table is fenced for conflicts; NULL keys are never indexed, so they are absent.
    pub fn range_index(
        &mut self,
        table: &str,
        index: &str,
        prefix: &Key,
        lower: Option<(&Value, bool)>,
        upper: Option<(&Value, bool)>,
    ) -> Result<Relation> {
        let p = self.table(table)?.storage.provenance();
        let result = self.range_index_inner(table, index, prefix, lower, upper);
        if result.is_err() {
            self.observe_control(p);
        }
        result
    }
    /// Record keys that can satisfy every filter an ordered index answers exactly, or
    /// `None` when no filter has one. A superset of the rows the filters accept: each
    /// filter is still evaluated on the rows that remain.
    ///
    /// An index answers a filter when it is ready, covers exactly the filtered column, and
    /// every filter value has exactly the column's type, so index key identity and order
    /// agree with comparison and no comparison the filter would make can fail. Rows with a
    /// NULL in the column have no entry and satisfy no filter.
    fn search_filter_set(
        &mut self,
        t: &Table,
        filters: &[SearchFilter],
    ) -> Result<Option<Vec<Identity>>> {
        Ok(self.search_filter_answer(t, filters, usize::MAX)?.0)
    }
    /// `search_filter_set`, how many of the filters it answered (the set is exact when all),
    /// and the answered filters left to facet codes. An equality filter whose values all have
    /// a facet code, on a table with codes, is read from its index only while it holds at most
    /// `most` records; past that it is left to a `CodeFilter`, checked on each posting, so a
    /// common value costs no index read.
    fn search_filter_answer<'f>(
        &mut self,
        t: &Table,
        filters: &'f [SearchFilter],
        most: usize,
    ) -> Result<(Option<Vec<Identity>>, usize, Vec<CodeFilter<'f>>)> {
        let mut coded = Vec::new();
        // Sorted record lists: an index entry's holders arrive in identity order, so the
        // filters intersect by walking them, with no set built per query.
        let mut allowed: Option<Vec<Identity>> = None;
        let mut answered = 0;
        for filter in filters {
            let field = filter.field();
            let Some(column) = t.columns.iter().find(|c| c.name == field) else {
                continue;
            };
            let Some(index) = t.indexes.iter().find(|i| {
                i.state == IndexState::Ready && i.columns.len() == 1 && i.columns[0] == field
            }) else {
                continue;
            };
            let base = format!(
                "{}{}:",
                access_prefix(t, &self.session.tenant, "ordered"),
                index.name
            );
            let exact = |value: &Value, ordering| column.data_type.holds_exactly(value, ordering);
            let mut found = Vec::new();
            let values = match filter {
                SearchFilter::Equals { value, .. } => std::slice::from_ref(value),
                SearchFilter::In { values, .. } => values.as_slice(),
                _ => &[],
            };
            match filter {
                SearchFilter::Equals { .. } | SearchFilter::In { .. }
                    if values.iter().all(|v| exact(v, false)) =>
                {
                    let codes: Vec<u128> = values.iter().map(facet_code).collect();
                    // Read only while the index can still beat checking codes.
                    let most = if !t.search.is_empty() && codes.iter().all(|c| *c != 0) {
                        most
                    } else {
                        usize::MAX
                    };
                    let mut over = false;
                    for value in values {
                        self.charge(1)?;
                        let entry = format!("{base}{}", hex(&encode_key(&vec![value.clone()])?));
                        let room = most.saturating_sub(found.len());
                        match self.working.access.holders_upto(&entry, room)? {
                            Some(held) => found.extend(held),
                            None => {
                                over = true;
                                break;
                            }
                        }
                    }
                    if over {
                        let column = t.columns.iter().position(|c| c.name == field);
                        let Some(column) = column else { continue };
                        answered += 1;
                        coded.push(CodeFilter {
                            column,
                            codes,
                            filter,
                        });
                        continue;
                    }
                    if values.len() > 1 {
                        found.sort_unstable();
                        found.dedup();
                    }
                }
                SearchFilter::Range { lower, upper, .. }
                    if (lower.is_some() || upper.is_some())
                        && lower.iter().chain(upper).all(|(v, _)| exact(v, true)) =>
                {
                    let (start, end) = ordered_bounds(
                        &base,
                        &vec![],
                        lower.as_ref().map(|(v, i)| (v, *i)),
                        upper.as_ref().map(|(v, i)| (v, *i)),
                    )?;
                    if start < end {
                        let mut entries = 0u64;
                        for entry in self.working.access.range(&start, &end) {
                            entries += 1;
                            found.extend(entry?.1);
                        }
                        self.charge(entries)?;
                        found.sort_unstable();
                        found.dedup();
                    }
                }
                _ => continue,
            }
            self.charge(1)?;
            answered += 1;
            allowed = Some(match allowed {
                Some(mut allowed) => {
                    let mut holds = ascending_member(&found);
                    allowed.retain(|key| holds(key));
                    allowed
                }
                None => found,
            });
        }
        Ok((allowed, answered, coded))
    }
    fn range_index_inner(
        &mut self,
        table: &str,
        index: &str,
        prefix: &Key,
        lower: Option<(&Value, bool)>,
        upper: Option<(&Value, bool)>,
    ) -> Result<Relation> {
        self.charge(1)?;
        let t = self.table(table)?;
        let columns = t
            .indexes
            .iter()
            .find(|i| i.name == index && i.state == IndexState::Ready)
            .map(|i| i.columns.clone())
            .ok_or(Error::NotFound)?;
        let bounded = lower.is_some() || upper.is_some();
        if prefix.len() + usize::from(bounded) > columns.len() {
            return Err(Error::Validation("index range arity".into()));
        }
        for c in &columns {
            self.check_field(table, c)?;
        }
        self.policy(table, false)?;
        if prefix.contains(&Value::Null)
            || lower.is_some_and(|(v, _)| v == &Value::Null)
            || upper.is_some_and(|(v, _)| v == &Value::Null)
        {
            return Err(Error::Unsupported("NULL index key; use a scan".into()));
        }
        let base = format!(
            "{}{index}:",
            access_prefix(&t, &self.session.tenant, "ordered")
        );
        let (start, end) = ordered_bounds(&base, prefix, lower, upper)?;
        self.read_range(
            table,
            std::ops::Bound::Included(entry_footprint(&start)),
            std::ops::Bound::Excluded(entry_footprint(&end)),
        );
        let mut result = Relation {
            rows: vec![],
            provenance: t.storage.provenance(),
        };
        if start < end {
            let mut refs = Vec::new();
            for entry in self.working.access.range(&start, &end) {
                refs.extend(entry?.1);
                if refs.len() > self.database.limits.rows {
                    return Err(Error::ResourceLimit("index range rows".into()));
                }
            }
            let mut bytes = 0usize;
            for k in &refs {
                self.charge(1)?;
                let Some(r) = self.working.records.get(k)? else {
                    continue;
                };
                bytes = bytes.saturating_add(crate::model::estimate_row(&r.row));
                if bytes > self.database.limits.transaction_bytes {
                    return Err(Error::ResourceLimit("index range memory".into()));
                }
                if let Some(row) = self.authorized(&t, &r, false)? {
                    result.provenance = result.provenance.union(row.provenance);
                    result.rows.push(row);
                }
            }
        }
        result.provenance = result.provenance.union(self.control);
        Ok(result)
    }
}

/// Start and end access-map entries of an ordered index for keys that begin with `prefix`
/// and whose next column lies within the bounds (`true` = inclusive).
fn ordered_bounds(
    base: &str,
    prefix: &Key,
    lower: Option<(&Value, bool)>,
    upper: Option<(&Value, bool)>,
) -> Result<(String, String)> {
    let edge = |next: Option<&Value>| -> Result<String> {
        let mut key = prefix.clone();
        key.extend(next.cloned());
        Ok(format!("{base}{}", hex(&encode_key(&key)?)))
    };
    // Entries are hex of an order-preserving, prefix-free key encoding. Hex digits sort
    // below 'g', so appending it steps just past every entry that extends a key.
    let past = |mut entry: String| {
        entry.push('g');
        entry
    };
    let start = match lower {
        None => edge(None)?,
        Some((value, true)) => edge(Some(value))?,
        Some((value, false)) => past(edge(Some(value))?),
    };
    let end = match upper {
        None => past(edge(None)?),
        Some((value, true)) => past(edge(Some(value))?),
        Some((value, false)) => edge(Some(value))?,
    };
    Ok((start, end))
}
