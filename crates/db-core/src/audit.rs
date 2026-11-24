//! The audit trail, kept beside the database state and never inside it.
//!
//! Events live in their own encrypted log under `<database>/audit`, bounded by age and by
//! bytes. Once the log passes half its byte budget it is compacted into a checkpoint holding
//! the newest events that fit in the other half, so disk use stays near `audit_bytes` and no
//! commit is ever refused for audit capacity. A memory database keeps the same bound in memory.
//!
//! Appends follow the commit rule: an event is written before the commit it describes is
//! reported, it is synced with that commit's batch, and an ambiguous write or sync leaves the
//! outcome unknown and stops writes. Events of a commit whose outcome was unknown may remain.

use crate::storage::FileBox;
use crate::{AuditEvent, Error, Limits, Result, storage::Store};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, path::Path};

/// Which commits leave an audit event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditPolicy {
    /// Security, catalog and administrative events only: logins, authentication failures,
    /// grants and roles, schema and routine changes, backup, restore, checkpoint, key
    /// rotation and volatile export. Ordinary data commits are recorded by the log itself.
    #[default]
    Security,
    /// Every commit as well, including memory-only ones.
    AllCommits,
}

/// A bounded read of the retained events. Every field narrows; absent fields match all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditQuery {
    pub since_unix: Option<u64>,
    pub until_unix: Option<u64>,
    pub operation: Option<String>,
    pub principal: Option<String>,
    /// The newest matching events are returned, oldest first. Defaults to and is capped at
    /// `MAX_AUDIT_READ`.
    pub limit: Option<usize>,
}

pub const MAX_AUDIT_READ: usize = 10_000;

pub(crate) enum AuditLog {
    Memory {
        events: VecDeque<(AuditEvent, u64)>,
        bytes: u64,
    },
    Durable(Box<Store>),
}

fn encoded(events: &[AuditEvent]) -> Result<Vec<u8>> {
    serde_json::to_vec(events).map_err(|_| Error::Validation("audit encoding".into()))
}

fn decoded(bytes: &[u8]) -> Result<Vec<AuditEvent>> {
    serde_json::from_slice(bytes).map_err(|_| Error::Corruption)
}

fn retained(event: &AuditEvent, limits: &Limits, now: u64) -> bool {
    event
        .timestamp_unix
        .saturating_add(limits.audit_retention_seconds)
        > now
}

/// The newest events that fit in `budget` bytes and are within retention, oldest first.
fn newest_within(
    events: Vec<AuditEvent>,
    budget: u64,
    limits: &Limits,
    now: u64,
) -> Result<Vec<AuditEvent>> {
    let mut kept = Vec::new();
    let mut bytes = 0u64;
    for event in events.into_iter().rev() {
        if !retained(&event, limits, now) {
            continue;
        }
        let size = encoded(std::slice::from_ref(&event))?.len() as u64;
        if bytes.saturating_add(size) > budget {
            break;
        }
        bytes += size;
        kept.push(event);
    }
    kept.reverse();
    Ok(kept)
}

impl AuditLog {
    pub(crate) fn memory() -> Self {
        Self::Memory {
            events: VecDeque::new(),
            bytes: 0,
        }
    }

    pub(crate) fn open(
        filesystem: std::sync::Arc<dyn crate::storage::FileSystem>,
        path: &Path,
        key: [u8; 32],
    ) -> Result<Self> {
        let (store, _) = Store::open_in(filesystem, path, key)?;
        Ok(Self::Durable(Box::new(store)))
    }

    /// Writes events ahead of the commit they describe. Durable ones are on stable storage
    /// only after the next sync; until then the caller reports nothing.
    pub(crate) fn append(&mut self, batch: &[AuditEvent], limits: &Limits, now: u64) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        match self {
            Self::Memory { events, bytes } => {
                for event in batch {
                    let size = encoded(std::slice::from_ref(event))?.len() as u64;
                    events.push_back((event.clone(), size));
                    *bytes += size;
                }
                while let Some((event, size)) = events.front() {
                    if *bytes <= limits.audit_bytes && retained(event, limits, now) {
                        break;
                    }
                    *bytes -= size;
                    events.pop_front();
                }
                Ok(())
            }
            Self::Durable(store) => Ok(store.append_unsynced(&encoded(batch)?)?),
        }
    }

    /// Whether a write of unknown outcome left the log unusable.
    pub(crate) fn durable_progress(&self) -> u64 {
        match self {
            Self::Durable(store) => store.durable_progress(),
            Self::Memory { .. } => 0,
        }
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        matches!(self, Self::Durable(store) if store.is_poisoned())
    }

    pub(crate) fn has_unsynced(&self) -> bool {
        matches!(self, Self::Durable(store) if store.has_unsynced())
    }

    pub(crate) fn discard_pending(&mut self) {
        if let Self::Durable(store) = self {
            store.discard_pending();
        }
    }

    pub(crate) fn begin_sync(&mut self) -> Result<Option<FileBox>> {
        match self {
            Self::Durable(store) if store.has_unsynced() => Ok(Some(store.begin_sync()?)),
            _ => Ok(None),
        }
    }

    pub(crate) fn finish_sync(&mut self, synced: bool) -> Result<()> {
        match self {
            Self::Durable(store) => Ok(store.finish_sync(synced)?),
            Self::Memory { .. } => Ok(()),
        }
    }

    /// Makes every written event durable.
    pub(crate) fn sync(&mut self) -> Result<()> {
        match self {
            Self::Durable(store) => Ok(store.sync()?),
            Self::Memory { .. } => Ok(()),
        }
    }

    /// Compacts the log once it has grown past half its budget: the newest retained events
    /// that fit in the other half become the checkpoint and the log starts empty. Called only
    /// with nothing unsynced, so a checkpoint never holds an event of unknown outcome.
    /// ponytail: compaction reads the whole log into memory, so `audit_bytes` bounds memory
    /// too; stream the checkpoint from the files if a budget larger than RAM is ever wanted.
    pub(crate) fn compact_if_due(&mut self, limits: &Limits, now: u64) -> Result<()> {
        let Self::Durable(store) = self else {
            return Ok(());
        };
        if store.has_unsynced() || store.logged_bytes() < limits.audit_bytes / 2 {
            return Ok(());
        }
        let events = Self::stored(store)?;
        let kept = newest_within(events, limits.audit_bytes / 2, limits, now)?;
        let bytes = encoded(&kept)?;
        store.checkpoint(&bytes)?;
        Ok(())
    }

    fn stored(store: &Store) -> Result<Vec<AuditEvent>> {
        let recovery = store.read_back()?;
        let mut events = match recovery.checkpoint {
            Some(bytes) => decoded(&bytes)?,
            None => Vec::new(),
        };
        for batch in recovery.batches {
            events.extend(decoded(&batch)?);
        }
        Ok(events)
    }

    /// Retained events matching `query`, oldest first.
    pub(crate) fn read(
        &self,
        query: &AuditQuery,
        limits: &Limits,
        now: u64,
    ) -> Result<Vec<AuditEvent>> {
        let all = match self {
            Self::Memory { events, .. } => events.iter().map(|(e, _)| e.clone()).collect(),
            Self::Durable(store) => Self::stored(store)?,
        };
        let limit = query.limit.unwrap_or(MAX_AUDIT_READ).min(MAX_AUDIT_READ);
        let mut matching: Vec<_> = all
            .into_iter()
            .filter(|e| retained(e, limits, now))
            .filter(|e| query.since_unix.is_none_or(|t| e.timestamp_unix >= t))
            .filter(|e| query.until_unix.is_none_or(|t| e.timestamp_unix <= t))
            .filter(|e| query.operation.as_ref().is_none_or(|o| &e.operation == o))
            .filter(|e| query.principal.as_ref().is_none_or(|p| &e.principal == p))
            .collect();
        let excess = matching.len().saturating_sub(limit);
        matching.drain(..excess);
        Ok(matching)
    }

    /// The highest commit sequence any stored event names.
    pub(crate) fn last_sequence(&self) -> Result<Option<u64>> {
        Ok(match self {
            Self::Memory { events, .. } => events.back().map(|(e, _)| e.sequence),
            Self::Durable(store) => Self::stored(store)?.iter().map(|e| e.sequence).max(),
        })
    }

    pub(crate) fn backup(&mut self, destination: &Path) -> Result<()> {
        match self {
            Self::Durable(store) => Ok(store.backup(destination)?),
            Self::Memory { .. } => Ok(()),
        }
    }

    #[cfg(any(test, feature = "simulation"))]
    pub(crate) fn set_fault(&mut self, fault: Option<crate::storage::FaultPoint>) {
        if let Self::Durable(store) = self {
            store.set_fault(fault);
        }
    }
}
