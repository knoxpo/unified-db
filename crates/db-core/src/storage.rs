//! Experimental encrypted, bounded persistence for normalized core batches.
//!
//! The caller owns transaction semantics. This module never interprets rows or
//! reruns user logic; only complete authenticated commit records are recovered.

use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use sha2::{Digest, Sha256};
mod fs;
pub(crate) mod runs;
pub use fs::{FileBox, FileSystem, RealFs, StorageFile, real};
#[cfg(any(test, feature = "simulation"))]
pub use fs::{SimFs, SimOp};

use std::{
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use thiserror::Error;

const WAL_MAGIC: &[u8; 8] = b"UDBWAL01";
const RUN_MAGIC: &[u8; 8] = b"UDBSST01";
const CURRENT_MAGIC: &[u8; 8] = b"UDBCUR01";
const FILE_HEADER: usize = 24;
const FRAME_HEADER: usize = 21;
const TAG_BYTES: usize = 16;
const CHUNK_BYTES: usize = 1024 * 1024;
pub const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// The log is zero-filled ahead of its records in extents of this size, doubling up to the
/// maximum, so a commit syncs data into existing space instead of growing the file.
const LOG_EXTENT_MIN: u64 = 1024 * 1024;
const LOG_EXTENT_MAX: u64 = 16 * 1024 * 1024;
/// Device sectors are written whole; one that never reached the disk reads as zeros here.
const SECTOR: u64 = 512;
/// The longest stretch one unsynced record can leave after the last complete one.
const MAX_LOG_TAIL: u64 = MAX_BATCH_BYTES as u64 + 1024 * 1024;
/// Zero bytes read past the tail's last nonzero byte. A frame ends in its 16 random tag bytes;
/// the chance that its last 64 bytes are all zero is negligible.
const TRAILING_ZEROS: u64 = 64;
const BEGIN: u8 = 1;
const CHUNK: u8 = 2;
const COMMIT: u8 = 3;
const MANIFEST: u8 = 4;
/// A log record holding several payloads of one group-commit batch. Single payloads are
/// written as they are, so older logs and single commits read unchanged.
const GROUP_MAGIC: &[u8; 8] = b"UDBGRP01";
const GROUP_HEADER: usize = 12;
const GROUP_ENTRY: usize = 8;
pub(crate) type FileId = [u8; 16];

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("storage corruption: {0}")]
    Corruption(String),
    #[error("storage unavailable: {0}")]
    Unavailable(String),
    #[error("commit outcome unknown; reopen and recover before continuing")]
    CommitUnknown,
}

#[derive(Debug, Default)]
pub struct Recovery {
    pub checkpoint: Option<Vec<u8>>,
    pub batches: Vec<Vec<u8>>,
}

pub(crate) struct SnapshotRecovery<T> {
    pub checkpoint: Option<T>,
    pub metadata: Option<[u8; 40]>,
    pub batches: Vec<Vec<u8>>,
}

/// Deterministic storage fault hooks. They do not bypass authentication or reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    BeforeAppend,
    MidFrame,
    BeforeSync,
    AfterSync,
    /// The log runs out of space partway through zero-filling a new extent.
    ExtensionFull,
    /// The process stops after a new extent is synced and before the record is written.
    AfterExtension,
    BeforeManifestInstall,
    AfterManifestInstall,
}

/// The most runs a generation names. Merging keeps the count well below this; the bound
/// keeps the manifest and each read's fan-out small.
pub(crate) const MAX_RUNS: usize = 20;

#[derive(Clone)]
struct Manifest {
    snapshot: Option<FileId>,
    wal: FileId,
    /// A log sealed when a background run checkpoint began: every record in it is synced,
    /// and recovery replays it before `wal`. Gone once that checkpoint is installed.
    sealed: Option<FileId>,
    /// The sorted runs holding records written out of memory, newest first. A newer run's
    /// entry, tombstone included, hides an older run's entry for the same key.
    runs: Vec<FileId>,
}

pub struct Store {
    fs: Arc<dyn FileSystem>,
    directory: PathBuf,
    key: [u8; 32],
    _lock: Box<dyn Send + Sync>,
    manifest: Manifest,
    wal: FileBox,
    /// Offset after the last record written; the file cursor rests here.
    wal_end: u64,
    /// Zero-filled length of the log file.
    wal_len: u64,
    sequence: u64,
    poisoned: bool,
    /// Records written since the last sync. Their outcome is unknown until `sync` returns.
    unsynced: bool,
    /// Payloads accepted since the last sync, written as one record when the sync begins.
    /// Recovery can tell a torn tail from damage only while at most one record is unsynced,
    /// so a group commit's batch reaches the log as a single record.
    pending: Vec<Vec<u8>>,
    pending_bytes: usize,
    /// Completed log syncs.
    syncs: u64,
    /// Snapshots installed. With `syncs`, how much has become durable since a point.
    installs: u64,
    fault: Option<FaultPoint>,
}

impl Store {
    pub fn open(path: impl AsRef<Path>, key: [u8; 32]) -> Result<(Self, Recovery), StorageError> {
        Self::open_in(real(), path, key)
    }

    /// Opens the store on `filesystem` instead of the operating system's.
    pub fn open_in(
        filesystem: Arc<dyn FileSystem>,
        path: impl AsRef<Path>,
        key: [u8; 32],
    ) -> Result<(Self, Recovery), StorageError> {
        let (store, recovered) =
            Self::open_with_checkpoint_in(filesystem, path, key, |reader, length| {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(
                        usize::try_from(length)
                            .map_err(|_| unavailable_message("record exceeds the address space"))?,
                    )
                    .map_err(|_| unavailable_message("insufficient memory for recovery"))?;
                reader.read_to_end(&mut bytes).map_err(unavailable)?;
                Ok(bytes)
            })?;
        Ok((
            store,
            Recovery {
                checkpoint: recovered.checkpoint,
                batches: recovered.batches,
            },
        ))
    }

    #[cfg(test)]
    pub(crate) fn open_with_checkpoint<T>(
        path: impl AsRef<Path>,
        key: [u8; 32],
        decode: impl FnOnce(&mut dyn Read, u64) -> Result<T, StorageError>,
    ) -> Result<(Self, SnapshotRecovery<T>), StorageError> {
        Self::open_with_checkpoint_in(real(), path, key, decode)
    }

    pub(crate) fn open_with_checkpoint_in<T>(
        filesystem: Arc<dyn FileSystem>,
        path: impl AsRef<Path>,
        key: [u8; 32],
        decode: impl FnOnce(&mut dyn Read, u64) -> Result<T, StorageError>,
    ) -> Result<(Self, SnapshotRecovery<T>), StorageError> {
        let fs = &*filesystem;
        let directory = create_directory_tree(fs, path.as_ref())?;
        let lock = fs.lock(&directory.join("LOCK")).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                unavailable_message("database directory is already locked")
            } else {
                unavailable(error)
            }
        })?;
        if fs.exists(&directory.join("INCOMPLETE")) {
            return Err(corruption("incomplete backup"));
        }
        let current = directory.join("CURRENT");
        let (manifest, recovery) = if fs.exists(&current) {
            let manifest = read_manifest(fs, &current, &key)?;
            let mut metadata = None;
            let checkpoint = match manifest.snapshot {
                Some(id) => {
                    let mut reader = SnapshotReader::open(fs, &run_path(&directory, id), id, key)?;
                    let length = u64::from_le_bytes(reader.metadata[..8].try_into().unwrap());
                    let decoded = decode(&mut reader, length);
                    if let Some(error) = reader.failure.take() {
                        return Err(error);
                    }
                    let decoded = decoded?;
                    if let Err(error) = io::copy(&mut reader, &mut io::sink()) {
                        return Err(reader.failure.take().unwrap_or_else(|| unavailable(error)));
                    }
                    metadata = Some(reader.metadata);
                    Some(decoded)
                }
                None => None,
            };
            let batches = read_logs(fs, &directory, &manifest, &key)?;
            (
                manifest,
                SnapshotRecovery {
                    checkpoint,
                    metadata,
                    batches,
                },
            )
        } else {
            for (name, _) in fs.list(&directory).map_err(unavailable)? {
                if name != "LOCK" {
                    return Err(corruption(
                        "missing CURRENT in a nonempty database directory",
                    ));
                }
            }
            (
                Manifest {
                    snapshot: None,
                    wal: [0; 16],
                    sealed: None,
                    runs: Vec::new(),
                },
                SnapshotRecovery {
                    checkpoint: None,
                    metadata: None,
                    batches: Vec::new(),
                },
            )
        };
        prepare_directories(fs, &directory)?;
        // shortcut: rewrite the recovered WAL on open to obtain a fresh nonce
        // namespace; replace this when segmented logs need bounded startup I/O.
        let (wal_id, mut wal) = create_data_file(fs, &directory.join("wal"), "log", WAL_MAGIC)?;
        let mut sequence = 0;
        for batch in &recovery.batches {
            write_record(&mut wal, WAL_MAGIC, wal_id, &key, &mut sequence, batch)?;
        }
        let wal_end = wal.stream_position().map_err(unavailable)?;
        let wal_len = extend_log(&mut wal, wal_end, wal_end, 1).map_err(unavailable)?;
        wal.sync_all().map_err(unavailable)?;
        sync_directory(fs, &directory.join("wal"))?;
        // Both logs' records are now in the new one.
        let manifest = Manifest {
            wal: wal_id,
            sealed: None,
            ..manifest
        };
        install_manifest(fs, &directory, &manifest, &key)?;
        let store = Self {
            fs: filesystem.clone(),
            directory,
            key,
            _lock: lock,
            manifest,
            wal,
            wal_end,
            wal_len,
            sequence,
            poisoned: false,
            unsynced: false,
            pending: Vec::new(),
            pending_bytes: 0,
            syncs: 0,
            installs: 0,
            fault: None,
        };
        // A merged run not yet installed when the process stopped is never named.
        if let Ok(entries) = fs.list(&store.directory.join("merge")) {
            for (name, _) in entries {
                let _ = fs.remove_file(&store.directory.join("merge").join(name));
            }
        }
        store.clean_obsolete_files();
        Ok((store, recovery))
    }

    #[cfg(any(test, feature = "simulation"))]
    pub fn set_fault(&mut self, fault: Option<FaultPoint>) {
        self.fault = fault;
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Writes one record and makes it durable.
    pub fn append(&mut self, payload: &[u8]) -> Result<(), StorageError> {
        self.append_unsynced(payload)?;
        self.sync()
    }

    pub fn syncs(&self) -> u64 {
        self.syncs
    }

    /// Grows whenever anything written becomes durable: a log sync or an installed snapshot.
    /// Unchanged across a span means nothing of that span reached stable storage.
    pub fn durable_progress(&self) -> u64 {
        self.syncs + self.installs
    }

    /// Whether a written record is not yet known to be on stable storage.
    pub fn has_unsynced(&self) -> bool {
        self.unsynced || !self.pending.is_empty()
    }

    /// Drops payloads accepted but not yet written, for a batch refused before any byte of
    /// it reached the log.
    pub fn discard_pending(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
    }

    /// Starts a sync the caller performs on the returned handle, without holding the store.
    /// Nothing else may use the store until `finish_sync`.
    pub fn begin_sync(&mut self) -> Result<FileBox, StorageError> {
        self.require_healthy()?;
        self.flush_pending()?;
        if self.take_fault(FaultPoint::BeforeSync) {
            return self.unknown();
        }
        match self.wal.try_clone() {
            Ok(log) => Ok(log),
            Err(_) => self.unknown(),
        }
    }

    /// Records how a sync started with `begin_sync` ended. Anything but a sync that returned
    /// leaves the records of unknown outcome and the store unusable.
    pub fn finish_sync(&mut self, synced: bool) -> Result<(), StorageError> {
        if !synced {
            return self.unknown();
        }
        self.syncs += 1;
        if self.take_fault(FaultPoint::AfterSync) {
            return self.unknown();
        }
        self.unsynced = false;
        Ok(())
    }

    /// Makes every record written so far durable, with one sync for all of them.
    pub fn sync(&mut self) -> Result<(), StorageError> {
        self.require_healthy()?;
        self.flush_pending()?;
        if !self.unsynced {
            return Ok(());
        }
        if self.take_fault(FaultPoint::BeforeSync) {
            return self.unknown();
        }
        // Data and the length needed to read it back; timestamps are not part of recovery.
        if self.wal.sync_data().is_err() {
            return self.unknown();
        }
        self.syncs += 1;
        if self.take_fault(FaultPoint::AfterSync) {
            return self.unknown();
        }
        // Cleared only on success: after any failure the records stay of unknown outcome.
        self.unsynced = false;
        Ok(())
    }

    /// Accepts one payload without making it durable. It is written with the others of its
    /// batch when the next sync begins and is on stable storage only once that sync returns;
    /// a caller must not report success before then.
    pub fn append_unsynced(&mut self, payload: &[u8]) -> Result<(), StorageError> {
        self.require_healthy()?;
        if payload.len() > MAX_BATCH_BYTES {
            return Err(unavailable_message("batch exceeds storage limit"));
        }
        if self.take_fault(FaultPoint::BeforeAppend) {
            return Err(unavailable_message("injected before append"));
        }
        // A group record holds at most one batch's worth; earlier payloads that would push
        // it past that are made durable first, so the log still holds one unsynced record.
        if !self.pending.is_empty()
            && self.pending_bytes + payload.len() + GROUP_ENTRY > MAX_BATCH_BYTES - GROUP_HEADER
        {
            self.sync()?;
        }
        self.pending_bytes += payload.len() + GROUP_ENTRY;
        self.pending.push(payload.to_vec());
        Ok(())
    }

    /// Writes the accepted payloads as one record: the single payload itself, or a group.
    fn flush_pending(&mut self) -> Result<(), StorageError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let payloads = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;
        // From here a failure may leave part of the record on the file: the payloads are of
        // unknown outcome until a sync returns, unless refused before any byte is written.
        let was_unsynced = self.unsynced;
        self.unsynced = true;
        let grouped;
        let payload: &[u8] = if payloads.len() == 1 {
            &payloads[0]
        } else {
            grouped = group(&payloads);
            &grouped
        };
        if self.take_fault(FaultPoint::MidFrame) {
            let metadata = record_metadata(payload);
            let frame = encode_frame(
                WAL_MAGIC,
                self.manifest.wal,
                &self.key,
                self.sequence,
                BEGIN,
                &metadata,
            )?;
            let _ = self.wal.write_all(&frame[..frame.len() / 2]);
            let _ = self.wal.sync_all();
            return self.unknown();
        }
        // The record's frames leave in one write; a failure anywhere is an unknown outcome.
        let first_sequence = self.sequence;
        let mut record = Vec::with_capacity(payload.len() + 512);
        if write_record(
            &mut record,
            WAL_MAGIC,
            self.manifest.wal,
            &self.key,
            &mut self.sequence,
            payload,
        )
        .is_err()
        {
            return self.unknown();
        }
        let length = record.len() as u64;
        if self.wal_end + length > self.wal_len {
            // No byte of this record has been written: running out of space here is a
            // refused commit, not an unknown one.
            let extended = if self.take_fault(FaultPoint::ExtensionFull) {
                // Part of the extent is written, then the device refuses the rest.
                self.wal
                    .seek(SeekFrom::Start(self.wal_len))
                    .and_then(|_| self.wal.write_all(&[0; 4096]))
                    .and_then(|()| Err(io::Error::other("injected full device")))
            } else {
                extend_log(&mut self.wal, self.wal_end, self.wal_len, length)
            };
            match extended {
                Ok(extended) => {
                    self.wal_len = extended;
                    if self.take_fault(FaultPoint::AfterExtension) {
                        return self.unknown();
                    }
                }
                Err(error) => {
                    self.sequence = first_sequence;
                    self.unsynced = was_unsynced;
                    if self.wal.seek(SeekFrom::Start(self.wal_end)).is_err() {
                        return self.unknown();
                    }
                    return Err(unavailable(error));
                }
            }
        }
        if self.wal.write_all(&record).is_err() {
            return self.unknown();
        }
        self.wal_end += length;
        self.unsynced = true;
        Ok(())
    }

    pub fn checkpoint(&mut self, payload: &[u8]) -> Result<(), StorageError> {
        self.checkpoint_with(|writer| writer.write_all(payload))
    }

    pub(crate) fn checkpoint_with(
        &mut self,
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
    ) -> Result<(), StorageError> {
        self.require_healthy()?;
        self.install_snapshot(write, self.key)
    }

    /// The key the current generation is encrypted under.
    pub(crate) fn key(&self) -> [u8; 32] {
        self.key
    }

    /// The runs the current generation names, opened, newest first; empty before the first
    /// run checkpoint.
    pub(crate) fn open_runs(&self) -> Result<Vec<Arc<runs::Run>>, StorageError> {
        self.manifest
            .runs
            .iter()
            .map(|id| {
                runs::Run::open(self.fs.clone(), &self.directory.join("runs"), *id, self.key)
                    .map(Arc::new)
            })
            .collect()
    }

    /// Runs the current generation names.
    pub(crate) fn run_count(&self) -> usize {
        self.manifest.runs.len()
    }

    /// Writes `entries` (in key order) as a new run under `key` that takes the place of the
    /// `replaced` newest runs, then installs it with a snapshot from `write` and a new empty
    /// log as one generation. `entries` must hold everything the replaced runs did that is
    /// still visible, so callers merge those runs into it. Replaced runs and the old snapshot
    /// are removed only after the new generation is installed; readers that still hold them
    /// keep reading through their open handles.
    pub(crate) fn checkpoint_with_run(
        &mut self,
        entries: impl IntoIterator<Item = Result<runs::Entry, StorageError>>,
        replaced: usize,
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
        key: [u8; 32],
    ) -> Result<(), StorageError> {
        self.require_healthy()?;
        let count = self.manifest.runs.len();
        if replaced > count
            || (key != self.key && replaced != count)
            || count - replaced >= MAX_RUNS
        {
            return Err(unavailable_message(
                "a run checkpoint must replace runs it names (all under a new key) and stay \
                 within the run bound",
            ));
        }
        let run = runs::write_run(&*self.fs, &self.directory.join("runs"), &key, entries)?;
        let mut kept = vec![run];
        kept.extend_from_slice(&self.manifest.runs[replaced..]);
        self.install_generation(write, key, kept)
    }

    pub fn rotate_key(&mut self, new_key: [u8; 32], snapshot: &[u8]) -> Result<(), StorageError> {
        self.rotate_key_with(new_key, |writer| writer.write_all(snapshot))
    }

    pub(crate) fn rotate_key_with(
        &mut self,
        new_key: [u8; 32],
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
    ) -> Result<(), StorageError> {
        self.require_healthy()?;
        self.install_snapshot(write, new_key)
    }

    pub fn backup(&mut self, destination: &Path) -> Result<(), StorageError> {
        self.backup_with(destination, |_| Ok(()))
    }

    /// Reads back the checkpoint and every record written to the log so far, synced or not.
    /// It holds all of them in memory, so it suits small side logs such as the audit trail.
    pub fn read_back(&self) -> Result<Recovery, StorageError> {
        let checkpoint = match self.manifest.snapshot {
            Some(id) => {
                let mut reader =
                    SnapshotReader::open(&*self.fs, &run_path(&self.directory, id), id, self.key)?;
                let mut bytes = Vec::new();
                let read = reader.read_to_end(&mut bytes);
                if let Some(error) = reader.failure.take() {
                    return Err(error);
                }
                read.map_err(unavailable)?;
                Some(bytes)
            }
            None => None,
        };
        let batches = read_logs(&*self.fs, &self.directory, &self.manifest, &self.key)?;
        Ok(Recovery {
            checkpoint,
            batches,
        })
    }

    /// Bytes of log records written since the last checkpoint.
    pub fn logged_bytes(&self) -> u64 {
        self.wal_end.saturating_sub(FILE_HEADER as u64)
    }

    /// Backs up into `destination`; `extra` adds files there before the backup is marked complete.
    pub fn backup_with(
        &mut self,
        destination: &Path,
        extra: impl FnOnce(&Path) -> Result<(), StorageError>,
    ) -> Result<(), StorageError> {
        self.require_healthy()?;
        if self.fs.exists(destination) {
            return Err(unavailable_message("backup destination already exists"));
        }
        self.wal.sync_all().map_err(unavailable)?;
        self.fs.create_dir(destination).map_err(unavailable)?;
        let destination = self.fs.canonicalize(destination).map_err(unavailable)?;
        let marker = create_private(&*self.fs, &destination.join("INCOMPLETE"))?;
        marker.sync_all().map_err(unavailable)?;
        prepare_directories(&*self.fs, &destination)?;
        for id in self.manifest.sealed.iter().chain([&self.manifest.wal]) {
            copy_synced(
                &*self.fs,
                &wal_path(&self.directory, *id),
                &wal_path(&destination, *id),
            )?;
        }
        if let Some(id) = self.manifest.snapshot {
            copy_synced(
                &*self.fs,
                &run_path(&self.directory, id),
                &run_path(&destination, id),
            )?;
        }
        for id in &self.manifest.runs {
            let id = *id;
            copy_synced(
                &*self.fs,
                &runs::run_file(&self.directory.join("runs"), id),
                &runs::run_file(&destination.join("runs"), id),
            )?;
        }
        copy_synced(
            &*self.fs,
            &self.directory.join("CURRENT"),
            &destination.join("CURRENT"),
        )?;
        sync_directory(&*self.fs, &destination.join("wal"))?;
        sync_directory(&*self.fs, &destination.join("runs"))?;
        extra(&destination)?;
        sync_directory(&*self.fs, &destination)?;
        self.fs
            .remove_file(&destination.join("INCOMPLETE"))
            .map_err(unavailable)?;
        sync_directory_chain(&*self.fs, &destination)?;
        Ok(())
    }

    fn install_snapshot(
        &mut self,
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
        key: [u8; 32],
    ) -> Result<(), StorageError> {
        self.install_generation(write, key, self.manifest.runs.clone())
    }

    /// Installs a snapshot, a new empty log and `run` as one generation, atomically.
    fn install_generation(
        &mut self,
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
        key: [u8; 32],
        runs: Vec<FileId>,
    ) -> Result<(), StorageError> {
        let snapshot_id = write_snapshot(&*self.fs, &self.directory, &key, &write)?;
        let (wal_id, mut wal) =
            create_data_file(&*self.fs, &self.directory.join("wal"), "log", WAL_MAGIC)?;
        let wal_end = FILE_HEADER as u64;
        let wal_len = extend_log(&mut wal, wal_end, wal_end, 1).map_err(unavailable)?;
        wal.sync_all().map_err(unavailable)?;
        sync_directory(&*self.fs, &self.directory.join("wal"))?;
        let manifest = Manifest {
            snapshot: Some(snapshot_id),
            wal: wal_id,
            sealed: None,
            runs,
        };
        if self.take_fault(FaultPoint::BeforeManifestInstall) {
            return Err(unavailable_message("injected before manifest installation"));
        }
        if install_manifest(&*self.fs, &self.directory, &manifest, &key).is_err() {
            return self.unknown();
        }
        if self.take_fault(FaultPoint::AfterManifestInstall) {
            return self.unknown();
        }
        self.wal = wal;
        self.wal_end = wal_end;
        self.wal_len = wal_len;
        self.sequence = 0;
        // The snapshot holds everything the old log did, written or not yet synced.
        self.unsynced = false;
        self.discard_pending();
        self.manifest = manifest;
        self.installs += 1;
        self.key = key;
        self.clean_obsolete_files();
        Ok(())
    }

    /// Seals the log and starts a new one, for a run checkpoint written in the background
    /// from the state as of now. Every record written so far must be synced. The manifest
    /// then names both logs, so recovery replays the sealed one first until `install_rotation`
    /// replaces it with the checkpoint's generation. Costs a new log file and a manifest
    /// install; the run and snapshot are written later, through the returned `Rotation`.
    pub(crate) fn rotate_log(&mut self) -> Result<Rotation, StorageError> {
        self.require_healthy()?;
        if self.has_unsynced() || self.manifest.sealed.is_some() {
            return Err(unavailable_message(
                "a log is sealed only when synced and no other is sealed",
            ));
        }
        let (wal_id, mut wal) =
            create_data_file(&*self.fs, &self.directory.join("wal"), "log", WAL_MAGIC)?;
        let wal_end = FILE_HEADER as u64;
        let wal_len = extend_log(&mut wal, wal_end, wal_end, 1).map_err(unavailable)?;
        wal.sync_all().map_err(unavailable)?;
        sync_directory(&*self.fs, &self.directory.join("wal"))?;
        let manifest = Manifest {
            wal: wal_id,
            sealed: Some(self.manifest.wal),
            ..self.manifest.clone()
        };
        // Nothing in either log is unsynced: a failed install loses no record, but which
        // manifest is current is unknown, so writes stop.
        if install_manifest(&*self.fs, &self.directory, &manifest, &self.key).is_err() {
            return self.unknown();
        }
        self.wal = wal;
        self.wal_end = wal_end;
        self.wal_len = wal_len;
        self.sequence = 0;
        self.manifest = manifest;
        Ok(Rotation {
            fs: self.fs.clone(),
            directory: self.directory.clone(),
            key: self.key,
            generation: self.installs,
            sealed: self.manifest.sealed.unwrap_or_default(),
            runs: self.manifest.runs.clone(),
        })
    }

    /// Installs what a background checkpoint wrote through `rotation`: its snapshot, and its
    /// run in place of the `replaced` newest runs, with the current log. False, installing
    /// nothing, when another generation was installed since the rotation (its snapshot
    /// already holds everything); the checkpoint's files are then removed as obsolete.
    pub(crate) fn install_rotation(
        &mut self,
        rotation: &Rotation,
        written: Written,
        replaced: usize,
    ) -> Result<bool, StorageError> {
        self.require_healthy()?;
        if self.installs != rotation.generation
            || self.key != rotation.key
            || self.manifest.sealed != Some(rotation.sealed)
        {
            self.clean_obsolete_files();
            return Ok(false);
        }
        // A merge installed since the rotation replaced only runs older than these.
        let count = self.manifest.runs.len();
        if replaced > rotation.runs.len()
            || !self.manifest.runs.starts_with(&rotation.runs[..replaced])
            || count + usize::from(written.run.is_some()) - replaced > MAX_RUNS
            || (written.run.is_none() && replaced > 0)
        {
            return Err(unavailable_message(
                "a background checkpoint must replace runs the generation names",
            ));
        }
        let mut runs: Vec<FileId> = written.run.into_iter().collect();
        runs.extend_from_slice(&self.manifest.runs[replaced..]);
        let manifest = Manifest {
            snapshot: Some(written.snapshot),
            wal: self.manifest.wal,
            sealed: None,
            runs,
        };
        if self.take_fault(FaultPoint::BeforeManifestInstall) {
            return Err(unavailable_message("injected before manifest installation"));
        }
        if install_manifest(&*self.fs, &self.directory, &manifest, &self.key).is_err() {
            return self.unknown();
        }
        if self.take_fault(FaultPoint::AfterManifestInstall) {
            return self.unknown();
        }
        self.manifest = manifest;
        self.installs += 1;
        self.clean_obsolete_files();
        Ok(true)
    }

    /// Starts merging the `count` newest runs into one, written in the background through
    /// the returned `Merge` while checkpoints go on adding runs in front of them.
    pub(crate) fn begin_merge(&self, count: usize) -> Result<Merge, StorageError> {
        self.require_healthy()?;
        if count < 2 || count > self.manifest.runs.len() || self.manifest.sealed.is_some() {
            return Err(unavailable_message(
                "a merge takes two or more runs the generation names, between checkpoints",
            ));
        }
        Ok(Merge {
            fs: self.fs.clone(),
            directory: self.directory.clone(),
            key: self.key,
            ids: self.manifest.runs[..count].to_vec(),
        })
    }

    /// Runs newer than those `merge` takes: the ones a checkpoint may fold into its own.
    pub(crate) fn runs_before(&self, merge: &Merge) -> usize {
        let first = merge.ids.first();
        self.manifest
            .runs
            .iter()
            .position(|id| Some(id) == first)
            .unwrap_or(0)
    }

    /// Installs a merged run in place of the runs it merged, wherever checkpoints since have
    /// put them. False, installing nothing, when they are no longer all named (a checkpoint
    /// replaced one, or the key changed); the merged run is then removed. The snapshot and
    /// the logs stay: a merge changes no record, only which runs hold them.
    pub(crate) fn install_merge(
        &mut self,
        merge: &Merge,
        run: FileId,
    ) -> Result<bool, StorageError> {
        self.require_healthy()?;
        let written = merge.directory.join("merge").join(file_name(run, "run"));
        let at = self
            .manifest
            .runs
            .windows(merge.ids.len())
            .position(|ids| ids == merge.ids);
        let Some(at) = at.filter(|_| self.key == merge.key) else {
            let _ = self.fs.remove_file(&written);
            return Ok(false);
        };
        let runs = self.directory.join("runs");
        self.fs
            .rename(&written, &runs::run_file(&runs, run))
            .map_err(unavailable)?;
        sync_directory(&*self.fs, &runs)?;
        let mut manifest = self.manifest.clone();
        manifest.runs.splice(at..at + merge.ids.len(), [run]);
        if install_manifest(&*self.fs, &self.directory, &manifest, &self.key).is_err() {
            return self.unknown();
        }
        self.manifest = manifest;
        // Only the merged runs: a checkpoint may be writing files of its own meanwhile.
        for id in &merge.ids {
            let _ = self.fs.remove_file(&runs::run_file(&runs, *id));
        }
        Ok(true)
    }

    fn clean_obsolete_files(&self) {
        let mut runs = vec![self.manifest.snapshot.map(|id| file_name(id, "sst"))];
        runs.extend(
            self.manifest
                .runs
                .iter()
                .map(|id| Some(file_name(*id, "run"))),
        );
        for (subdir, keep) in [
            (
                "wal",
                vec![
                    Some(file_name(self.manifest.wal, "log")),
                    self.manifest.sealed.map(|id| file_name(id, "log")),
                ],
            ),
            ("runs", runs),
        ] {
            if let Ok(entries) = self.fs.list(&self.directory.join(subdir)) {
                for (name, _) in entries {
                    if !keep
                        .iter()
                        .flatten()
                        .any(|kept| Some(kept.as_str()) == name.to_str())
                    {
                        let _ = self.fs.remove_file(&self.directory.join(subdir).join(name));
                    }
                }
            }
        }
    }

    fn take_fault(&mut self, point: FaultPoint) -> bool {
        if self.fault == Some(point) {
            self.fault = None;
            true
        } else {
            false
        }
    }

    fn require_healthy(&self) -> Result<(), StorageError> {
        if self.poisoned {
            Err(StorageError::CommitUnknown)
        } else {
            Ok(())
        }
    }

    fn unknown<T>(&mut self) -> Result<T, StorageError> {
        self.poisoned = true;
        Err(StorageError::CommitUnknown)
    }
}

fn prepare_directories(fs: &dyn FileSystem, directory: &Path) -> Result<(), StorageError> {
    for name in ["wal", "runs", "merge"] {
        fs.create_dir_all(&directory.join(name))
            .map_err(unavailable)?;
    }
    sync_directory(fs, directory)
}

fn create_directory_tree(fs: &dyn FileSystem, directory: &Path) -> Result<PathBuf, StorageError> {
    fs.create_dir_all(directory).map_err(unavailable)?;
    let directory = fs.canonicalize(directory).map_err(unavailable)?;
    // Persist every parent entry, including ancestors left by an interrupted
    // initialization. Canonicalization keeps relative paths on their real tree.
    sync_directory_chain(fs, &directory)?;
    Ok(directory)
}

fn sync_directory_chain(fs: &dyn FileSystem, directory: &Path) -> Result<(), StorageError> {
    for ancestor in directory.ancestors() {
        sync_directory(fs, ancestor)?;
    }
    Ok(())
}

fn create_private(fs: &dyn FileSystem, path: &Path) -> Result<FileBox, StorageError> {
    fs.create_new(path).map_err(unavailable)
}

fn random_id() -> Result<FileId, StorageError> {
    let mut id = [0; 16];
    getrandom::getrandom(&mut id).map_err(|_| unavailable_message("entropy unavailable"))?;
    Ok(id)
}

fn create_data_file(
    fs: &dyn FileSystem,
    directory: &Path,
    extension: &str,
    magic: &[u8; 8],
) -> Result<(FileId, FileBox), StorageError> {
    for _ in 0..8 {
        let id = random_id()?;
        let path = directory.join(file_name(id, extension));
        if fs.exists(&path) {
            continue;
        }
        let mut file = create_private(fs, &path)?;
        file.write_all(&file_header(magic, id))
            .map_err(unavailable)?;
        return Ok((id, file));
    }
    Err(unavailable_message(
        "could not allocate a unique file identity",
    ))
}

fn group(payloads: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(
        GROUP_HEADER
            + payloads
                .iter()
                .map(|p| p.len() + GROUP_ENTRY)
                .sum::<usize>(),
    );
    bytes.extend_from_slice(GROUP_MAGIC);
    bytes.extend_from_slice(&(payloads.len() as u32).to_le_bytes());
    for payload in payloads {
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(payload);
    }
    bytes
}

/// Splits group records back into the payloads they hold, in order.
fn ungroup(records: Vec<Vec<u8>>) -> Result<Vec<Vec<u8>>, StorageError> {
    let mut payloads = Vec::with_capacity(records.len());
    for record in records {
        let Some(rest) = record.strip_prefix(GROUP_MAGIC.as_slice()) else {
            payloads.push(record);
            continue;
        };
        let malformed = || corruption("malformed group record");
        let count = u32::from_le_bytes(rest.get(..4).ok_or_else(malformed)?.try_into().unwrap());
        let mut rest = &rest[4..];
        for _ in 0..count {
            let length =
                u64::from_le_bytes(rest.get(..8).ok_or_else(malformed)?.try_into().unwrap());
            let length = usize::try_from(length).map_err(|_| malformed())?;
            let payload = rest.get(8..8 + length).ok_or_else(malformed)?;
            payloads.push(payload.to_vec());
            rest = &rest[8 + length..];
        }
        if !rest.is_empty() {
            return Err(malformed());
        }
    }
    Ok(payloads)
}

fn file_header(magic: &[u8; 8], id: FileId) -> [u8; FILE_HEADER] {
    let mut bytes = [0; FILE_HEADER];
    bytes[..8].copy_from_slice(magic);
    bytes[8..].copy_from_slice(&id);
    bytes
}

fn record_metadata(payload: &[u8]) -> [u8; 40] {
    let mut metadata = [0; 40];
    metadata[..8].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    metadata[8..].copy_from_slice(&Sha256::digest(payload));
    metadata
}

struct RecordMeasure {
    length: u64,
    limit: u64,
    hash: Sha256,
}
impl RecordMeasure {
    fn new(limit: u64) -> Self {
        Self {
            length: 0,
            limit,
            hash: Sha256::new(),
        }
    }
    fn metadata(&self) -> [u8; 40] {
        let mut metadata = [0; 40];
        metadata[..8].copy_from_slice(&self.length.to_le_bytes());
        metadata[8..].copy_from_slice(&self.hash.clone().finalize());
        metadata
    }
}
impl Write for RecordMeasure {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.length = self
            .length
            .checked_add(bytes.len() as u64)
            .filter(|length| *length <= self.limit)
            .ok_or_else(|| io::Error::other("snapshot exceeds storage limit"))?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct SnapshotWriter<'a> {
    file: &'a mut FileBox,
    id: FileId,
    key: &'a [u8; 32],
    sequence: &'a mut u64,
    buffer: Vec<u8>,
    measured: RecordMeasure,
}
impl Write for SnapshotWriter<'_> {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let length = self.measured.write(bytes)?;
        while !bytes.is_empty() {
            let take = bytes.len().min(CHUNK_BYTES - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == CHUNK_BYTES {
                self.flush()?;
            }
        }
        Ok(length)
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            write_frame(
                self.file,
                RUN_MAGIC,
                self.id,
                self.key,
                self.sequence,
                CHUNK,
                &self.buffer,
            )
            .map_err(io::Error::other)?;
            self.buffer.clear();
        }
        Ok(())
    }
}

fn encode_frame(
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    sequence: u64,
    kind: u8,
    plaintext: &[u8],
) -> Result<Vec<u8>, StorageError> {
    if plaintext.len() > CHUNK_BYTES {
        return Err(unavailable_message("frame exceeds storage limit"));
    }
    let mut header = [0; FRAME_HEADER];
    header[..4].copy_from_slice(&((plaintext.len() + TAG_BYTES) as u32).to_le_bytes());
    header[4..12].copy_from_slice(&sequence.to_le_bytes());
    header[12] = kind;
    header[13..17].copy_from_slice(&(plaintext.len() as u32).to_le_bytes());
    let header_hash = Sha256::digest(&header[..17]);
    header[17..].copy_from_slice(&header_hash[..4]);
    let mut nonce = [0; 24];
    nonce[..16].copy_from_slice(&id);
    nonce[16..].copy_from_slice(&sequence.to_be_bytes());
    let mut aad = Vec::with_capacity(FILE_HEADER + FRAME_HEADER);
    aad.extend_from_slice(&file_header(magic, id));
    aad.extend_from_slice(&header);
    let cipher = XChaCha20Poly1305::new(key.into());
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| unavailable_message("encryption failed"))?;
    let mut bytes = Vec::with_capacity(FRAME_HEADER + ciphertext.len());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(&ciphertext);
    Ok(bytes)
}

fn write_frame(
    file: &mut impl Write,
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    sequence: &mut u64,
    kind: u8,
    plaintext: &[u8],
) -> Result<(), StorageError> {
    let next = sequence
        .checked_add(1)
        .ok_or_else(|| unavailable_message("frame sequence exhausted"))?;
    let bytes = encode_frame(magic, id, key, *sequence, kind, plaintext)?;
    file.write_all(&bytes).map_err(unavailable)?;
    *sequence = next;
    Ok(())
}

fn write_record(
    file: &mut impl Write,
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    sequence: &mut u64,
    payload: &[u8],
) -> Result<(), StorageError> {
    let metadata = record_metadata(payload);
    write_frame(file, magic, id, key, sequence, BEGIN, &metadata)?;
    for chunk in payload.chunks(CHUNK_BYTES) {
        write_frame(file, magic, id, key, sequence, CHUNK, chunk)?;
    }
    write_frame(file, magic, id, key, sequence, COMMIT, &metadata)
}

enum FrameRead {
    End,
    Torn,
    Frame(u8, Vec<u8>),
}

// Only authenticated chunks reach the decoder; publication waits for the record's
// complete length/hash, COMMIT and end-of-file checks, even if the decoder stops early.
struct SnapshotReader {
    file: FileBox,
    id: FileId,
    key: [u8; 32],
    sequence: u64,
    metadata: [u8; 40],
    measured: RecordMeasure,
    chunk: Vec<u8>,
    offset: usize,
    complete: bool,
    failure: Option<StorageError>,
}
impl SnapshotReader {
    fn open(
        fs: &dyn FileSystem,
        path: &Path,
        id: FileId,
        key: [u8; 32],
    ) -> Result<Self, StorageError> {
        let mut file = open_data_file(fs, path, RUN_MAGIC, id)?;
        let FrameRead::Frame(BEGIN, bytes) = read_frame(&mut file, RUN_MAGIC, id, &key, 0)? else {
            return Err(corruption("invalid snapshot begin"));
        };
        let metadata: [u8; 40] = bytes
            .try_into()
            .map_err(|_| corruption("invalid snapshot metadata"))?;
        let length = u64::from_le_bytes(metadata[..8].try_into().unwrap());
        if length > MAX_SNAPSHOT_BYTES || length > file.size().map_err(unavailable)? {
            return Err(corruption("record length exceeds bounds"));
        }
        Ok(Self {
            file,
            id,
            key,
            sequence: 1,
            metadata,
            measured: RecordMeasure::new(length),
            chunk: Vec::new(),
            offset: 0,
            complete: false,
            failure: None,
        })
    }

    fn read_checked(&mut self, output: &mut [u8]) -> Result<usize, StorageError> {
        if output.is_empty() {
            return Ok(0);
        }
        while self.offset == self.chunk.len() {
            if self.complete {
                return Ok(0);
            }
            let frame = read_frame(&mut self.file, RUN_MAGIC, self.id, &self.key, self.sequence)?;
            self.sequence = self
                .sequence
                .checked_add(1)
                .ok_or_else(|| corruption("frame sequence overflow"))?;
            match frame {
                FrameRead::Frame(CHUNK, bytes) => {
                    self.measured
                        .write_all(&bytes)
                        .map_err(|_| corruption("record contains excess bytes"))?;
                    self.chunk = bytes;
                    self.offset = 0;
                }
                FrameRead::Frame(COMMIT, metadata) => {
                    if metadata.as_slice() != self.metadata
                        || self.measured.metadata() != self.metadata
                    {
                        return Err(corruption("snapshot commit checksum mismatch"));
                    }
                    if !matches!(
                        read_frame(&mut self.file, RUN_MAGIC, self.id, &self.key, self.sequence)?,
                        FrameRead::End
                    ) {
                        return Err(corruption("snapshot requires exactly one complete record"));
                    }
                    self.complete = true;
                    return Ok(0);
                }
                _ => return Err(corruption("incomplete or invalid snapshot record")),
            }
        }
        let length = output.len().min(self.chunk.len() - self.offset);
        output[..length].copy_from_slice(&self.chunk[self.offset..self.offset + length]);
        self.offset += length;
        Ok(length)
    }
}
impl Read for SnapshotReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if let Some(error) = &self.failure {
            return Err(io::Error::other(error.to_string()));
        }
        match self.read_checked(output) {
            Ok(length) => Ok(length),
            Err(error) => {
                let message = error.to_string();
                self.failure = Some(error);
                Err(io::Error::other(message))
            }
        }
    }
}

fn read_frame(
    file: &mut FileBox,
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    expected_sequence: u64,
) -> Result<FrameRead, StorageError> {
    let mut header = [0; FRAME_HEADER];
    match file.read(&mut header[..1]) {
        Ok(0) => return Ok(FrameRead::End),
        Ok(_) => {}
        Err(error) => return Err(unavailable(error)),
    }
    if let Err(error) = file.read_exact(&mut header[1..]) {
        return if error.kind() == io::ErrorKind::UnexpectedEof {
            Ok(FrameRead::Torn)
        } else {
            Err(unavailable(error))
        };
    }
    if Sha256::digest(&header[..17])[..4] != header[17..] {
        return Err(corruption("frame header checksum mismatch"));
    }
    let cipher_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    let sequence = u64::from_le_bytes(header[4..12].try_into().unwrap());
    let plain_len = u32::from_le_bytes(header[13..17].try_into().unwrap()) as usize;
    if sequence != expected_sequence
        || plain_len > CHUNK_BYTES
        || cipher_len != plain_len + TAG_BYTES
    {
        return Err(corruption("invalid frame bounds or sequence"));
    }
    let mut ciphertext = vec![0; cipher_len];
    if let Err(error) = file.read_exact(&mut ciphertext) {
        return if error.kind() == io::ErrorKind::UnexpectedEof {
            Ok(FrameRead::Torn)
        } else {
            Err(unavailable(error))
        };
    }
    let mut nonce = [0; 24];
    nonce[..16].copy_from_slice(&id);
    nonce[16..].copy_from_slice(&sequence.to_be_bytes());
    let mut aad = Vec::with_capacity(FILE_HEADER + FRAME_HEADER);
    aad.extend_from_slice(&file_header(magic, id));
    aad.extend_from_slice(&header);
    let plaintext = XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| corruption("frame authentication failed"))?;
    Ok(FrameRead::Frame(header[12], plaintext))
}

fn open_data_file(
    fs: &dyn FileSystem,
    path: &Path,
    magic: &[u8; 8],
    id: FileId,
) -> Result<FileBox, StorageError> {
    let mut file = fs.open(path).map_err(unavailable)?;
    let mut header = [0; FILE_HEADER];
    file.read_exact(&mut header)
        .map_err(|_| corruption("truncated file header"))?;
    if header != file_header(magic, id) {
        return Err(corruption(
            "unsupported file version or mismatched file identity",
        ));
    }
    Ok(file)
}

fn read_records(
    fs: &dyn FileSystem,
    path: &Path,
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    max_payload: u64,
    allow_incomplete: bool,
) -> Result<Vec<Vec<u8>>, StorageError> {
    let mut file = open_data_file(fs, path, magic, id)?;
    let file_size = file.size().map_err(unavailable)?;
    let mut sequence = 0;
    let mut records = Vec::new();
    let mut pending: Option<([u8; 40], Vec<u8>)> = None;
    // Sequence of the pending record's COMMIT frame, known once its BEGIN is read.
    let mut record_last = None;
    loop {
        let offset = file.stream_position().map_err(unavailable)?;
        let frame = match read_frame(&mut file, magic, id, key, sequence) {
            // A log ends in preallocated zeros, and its one unsynced record may be only
            // partly on disk. Anything else that fails here is damage.
            Err(StorageError::Corruption(_)) if allow_incomplete => {
                let tail = LogTail {
                    magic,
                    id,
                    key,
                    offset,
                    expected: sequence,
                    record_last,
                };
                tail.classify(&mut file)?;
                break;
            }
            frame => frame?,
        };
        let (kind, plaintext) = match frame {
            FrameRead::End => {
                if pending.is_some() && !allow_incomplete {
                    return Err(corruption("incomplete snapshot record"));
                }
                break;
            }
            FrameRead::Torn => {
                if !allow_incomplete {
                    return Err(corruption("torn snapshot frame"));
                }
                break;
            }
            FrameRead::Frame(kind, plaintext) => (kind, plaintext),
        };
        sequence = sequence
            .checked_add(1)
            .ok_or_else(|| corruption("frame sequence overflow"))?;
        match kind {
            BEGIN => {
                if pending.is_some() || plaintext.len() != 40 {
                    return Err(corruption("invalid record begin"));
                }
                let metadata: [u8; 40] = plaintext.try_into().unwrap();
                let len = u64::from_le_bytes(metadata[..8].try_into().unwrap());
                if len > max_payload || len > file_size {
                    return Err(corruption("record length exceeds bounds"));
                }
                let capacity = usize::try_from(len)
                    .map_err(|_| unavailable_message("record exceeds the address space"))?;
                let mut payload = Vec::new();
                // BEGIN is authenticated and bounded above. Exact reservation
                // avoids a second power-of-two buffer for large checkpoints.
                payload
                    .try_reserve_exact(capacity)
                    .map_err(|_| unavailable_message("insufficient memory for recovery"))?;
                pending = Some((metadata, payload));
                // `sequence` already counts this BEGIN; its chunks and COMMIT follow.
                record_last = Some(sequence + len.div_ceil(CHUNK_BYTES as u64));
            }
            CHUNK => {
                let Some((metadata, payload)) = pending.as_mut() else {
                    return Err(corruption("chunk outside a record"));
                };
                let expected_len = u64::from_le_bytes(metadata[..8].try_into().unwrap());
                if payload.len() as u64 + plaintext.len() as u64 > expected_len {
                    return Err(corruption("record contains excess bytes"));
                }
                payload
                    .try_reserve(plaintext.len())
                    .map_err(|_| unavailable_message("insufficient memory for recovery"))?;
                payload.extend_from_slice(&plaintext);
            }
            COMMIT => {
                let Some((metadata, payload)) = pending.take() else {
                    return Err(corruption("commit outside a record"));
                };
                if plaintext.as_slice() != metadata || record_metadata(&payload) != metadata {
                    return Err(corruption("commit length or digest mismatch"));
                }
                records
                    .try_reserve(1)
                    .map_err(|_| unavailable_message("insufficient memory for recovery"))?;
                records.push(payload);
                record_last = None;
            }
            _ => return Err(corruption("unknown required frame kind")),
        }
    }
    Ok(records)
}

/// Zero-fills the log from `len` until `need` more bytes fit after `end`, syncs the new
/// length, and returns the cursor to `end`. Returns the new length.
fn extend_log(file: &mut FileBox, end: u64, len: u64, need: u64) -> io::Result<u64> {
    let mut target = len;
    while end + need > target {
        target += target.clamp(LOG_EXTENT_MIN, LOG_EXTENT_MAX);
    }
    if target > len {
        file.seek(SeekFrom::Start(len))?;
        let zeros = vec![0; LOG_EXTENT_MIN as usize];
        let mut remaining = target - len;
        while remaining > 0 {
            let step = remaining.min(zeros.len() as u64) as usize;
            file.write_all(&zeros[..step])?;
            remaining -= step as u64;
        }
        // The one sync that changes the file's length; record syncs then carry data only.
        file.sync_all()?;
        file.seek(SeekFrom::Start(end))?;
    }
    Ok(target)
}

/// The bytes after the last complete frame of a log, where a frame failed to read.
///
/// Commits are serialized and a failed sync stops the writer, so at most one record was
/// ever written without being synced, and it is the last. What remains of it differs from
/// what was written only by absence: a sector that did not reach the disk, or a write that
/// stopped, reads as the zeros the log was filled with. A frame that fails without such a
/// gap was written whole and then changed, and so is anything followed by a later record.
struct LogTail<'a> {
    magic: &'a [u8; 8],
    id: FileId,
    key: &'a [u8; 32],
    offset: u64,
    /// Sequence the failed frame should carry.
    expected: u64,
    /// Sequence of the COMMIT of the record the failed frame belongs to, when its BEGIN
    /// was read.
    record_last: Option<u64>,
}
impl LogTail<'_> {
    /// `Ok` when the log ends here: only zeros follow, or one torn record does.
    fn classify(&self, file: &mut FileBox) -> Result<(), StorageError> {
        let Some(tail) = self.read(file)? else {
            return Ok(());
        };
        let at = |index: usize| tail.get(index).copied().unwrap_or(0);
        let zero = |from: usize, to: usize| (from..to).all(|index| at(index) == 0);
        // A whole sector at or after the failed frame's start, overlapping `0..to`. The
        // sector that holds the start also holds earlier, acknowledged bytes.
        let missing_sector = |to: usize| {
            let mut sector = self.offset.div_ceil(SECTOR) * SECTOR;
            while sector < self.offset + to as u64 {
                let start = (sector - self.offset) as usize;
                if zero(start, start + SECTOR as usize) {
                    return true;
                }
                sector += SECTOR;
            }
            false
        };
        let mut header = [0; FRAME_HEADER];
        for (index, byte) in header.iter_mut().enumerate() {
            *byte = at(index);
        }
        // A frame that starts mid-sector shares that sector with the record before it. If the
        // sector never reached the disk, this frame's part of it reads as zeros, however few
        // bytes that is. Only a header that fails its checksum can be cut that way: a header
        // whose bytes all landed passes it.
        let shared = ((SECTOR - self.offset % SECTOR) % SECTOR) as usize;
        let shared_missing = shared > 0 && zero(0, shared.min(FRAME_HEADER));
        let torn = if Sha256::digest(&header[..17])[..4] == header[17..] {
            // The header was written whole, so its claims are the writer's.
            let cipher_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
            let sequence = u64::from_le_bytes(header[4..12].try_into().unwrap());
            let plain_len = u32::from_le_bytes(header[13..17].try_into().unwrap()) as usize;
            if sequence != self.expected
                || plain_len > CHUNK_BYTES
                || cipher_len != plain_len + TAG_BYTES
            {
                return Err(corruption("invalid frame bounds or sequence"));
            }
            let extent = FRAME_HEADER + cipher_len;
            // An authentication tag of zeros was never written.
            zero(extent - TAG_BYTES, extent) || missing_sector(extent)
        } else {
            shared_missing || zero(17, FRAME_HEADER) || missing_sector(FRAME_HEADER)
        };
        if !torn {
            return Err(corruption("log frame changed after it was written"));
        }
        // Frames of the torn record itself may have reached the disk. A later record, or a
        // frame out of order, means acknowledged data follows the gap.
        // ponytail: tries every byte offset of the tail, which is at most one record long;
        // add a resynchronization marker to frames if recovery of a large torn record matters.
        let mut frames = Vec::new();
        let mut position = 1;
        while position + FRAME_HEADER <= tail.len() {
            match self.frame_at(&tail, position) {
                Some((kind, sequence, extent)) => {
                    frames.push((kind, sequence));
                    position += extent;
                }
                None => position += 1,
            }
        }
        let last = self.record_last.or_else(|| {
            frames
                .iter()
                .find(|(kind, _)| *kind == COMMIT)
                .map(|(_, sequence)| *sequence)
        });
        if frames.iter().any(|(kind, sequence)| {
            *kind == BEGIN
                || *sequence <= self.expected
                || last.is_some_and(|last| *sequence > last)
        }) {
            return Err(corruption(
                "acknowledged log records follow a damaged frame",
            ));
        }
        Ok(())
    }

    /// The tail up to its last nonzero byte; `None` when it is all zeros.
    fn read(&self, file: &mut FileBox) -> Result<Option<Vec<u8>>, StorageError> {
        file.seek(SeekFrom::Start(self.offset))
            .map_err(unavailable)?;
        let mut buffer = vec![0; 64 * 1024];
        let (mut position, mut end) = (self.offset, None);
        loop {
            let read = file.read(&mut buffer).map_err(unavailable)?;
            if read == 0 {
                break;
            }
            if let Some(index) = buffer[..read].iter().rposition(|byte| *byte != 0) {
                end = Some(position + index as u64 + 1);
            }
            position += read as u64;
        }
        let Some(end) = end else {
            return Ok(None);
        };
        // The last frame may itself end in zero bytes (its tag is random), so the tail runs a
        // little past the last nonzero byte; cut there, that frame would go unrecognised and
        // acknowledged records after damage would pass for a torn tail.
        let end = (end + TRAILING_ZEROS).min(position);
        if end - self.offset > MAX_LOG_TAIL + TRAILING_ZEROS {
            return Err(corruption("log tail is longer than one record"));
        }
        let mut tail = vec![0; (end - self.offset) as usize];
        file.seek(SeekFrom::Start(self.offset))
            .map_err(unavailable)?;
        file.read_exact(&mut tail).map_err(unavailable)?;
        Ok(Some(tail))
    }

    /// Kind, sequence and length of an authentic frame starting at `position`.
    fn frame_at(&self, tail: &[u8], position: usize) -> Option<(u8, u64, usize)> {
        let header: [u8; FRAME_HEADER] = tail[position..position + FRAME_HEADER].try_into().ok()?;
        let cipher_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let plain_len = u32::from_le_bytes(header[13..17].try_into().unwrap()) as usize;
        let extent = FRAME_HEADER + cipher_len;
        if plain_len > CHUNK_BYTES
            || cipher_len != plain_len + TAG_BYTES
            || position + extent > tail.len()
            || Sha256::digest(&header[..17])[..4] != header[17..]
        {
            return None;
        }
        let sequence = u64::from_le_bytes(header[4..12].try_into().unwrap());
        let mut nonce = [0; 24];
        nonce[..16].copy_from_slice(&self.id);
        nonce[16..].copy_from_slice(&sequence.to_be_bytes());
        let mut aad = Vec::with_capacity(FILE_HEADER + FRAME_HEADER);
        aad.extend_from_slice(&file_header(self.magic, self.id));
        aad.extend_from_slice(&header);
        XChaCha20Poly1305::new(self.key.into())
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &tail[position + FRAME_HEADER..position + extent],
                    aad: &aad,
                },
            )
            .ok()
            .map(|_| (header[12], sequence, extent))
    }
}

fn install_manifest(
    fs: &dyn FileSystem,
    directory: &Path,
    manifest: &Manifest,
    key: &[u8; 32],
) -> Result<(), StorageError> {
    let id = random_id()?;
    let temporary = directory.join(format!("CURRENT-{}", hex(id)));
    let mut file = create_private(fs, &temporary)?;
    file.write_all(&file_header(CURRENT_MAGIC, id))
        .map_err(unavailable)?;
    // 33 bytes without a run, as before runs existed; then a run count and the run ids,
    // newest first (one run is the 50-byte layout of a single-run manifest). Flag bit 1 marks
    // a sealed log, its id right after the current log's; earlier binaries refuse that flag.
    let mut payload = vec![0; 33];
    payload[0] = u8::from(manifest.snapshot.is_some()) | u8::from(manifest.sealed.is_some()) << 1;
    payload[1..17].copy_from_slice(&manifest.snapshot.unwrap_or([0; 16]));
    payload[17..33].copy_from_slice(&manifest.wal);
    if let Some(sealed) = &manifest.sealed {
        payload.extend_from_slice(sealed);
    }
    if !manifest.runs.is_empty() {
        payload.push(manifest.runs.len() as u8);
        for run in &manifest.runs {
            payload.extend_from_slice(run);
        }
    }
    write_frame(
        &mut file,
        CURRENT_MAGIC,
        id,
        key,
        &mut 0,
        MANIFEST,
        &payload,
    )?;
    file.sync_all().map_err(unavailable)?;
    fs.rename(&temporary, &directory.join("CURRENT"))
        .map_err(unavailable)?;
    sync_directory(fs, directory)
}

fn read_manifest(
    fs: &dyn FileSystem,
    path: &Path,
    key: &[u8; 32],
) -> Result<Manifest, StorageError> {
    let mut file = fs.open(path).map_err(unavailable)?;
    let mut header = [0; FILE_HEADER];
    file.read_exact(&mut header)
        .map_err(|_| corruption("truncated manifest header"))?;
    if &header[..8] != CURRENT_MAGIC {
        return Err(corruption("unsupported manifest version"));
    }
    let id = header[8..].try_into().unwrap();
    let payload = match read_frame(&mut file, CURRENT_MAGIC, id, key, 0)? {
        FrameRead::Frame(MANIFEST, payload)
            if (33..=50 + 16 * MAX_RUNS).contains(&payload.len()) =>
        {
            payload
        }
        _ => return Err(corruption("incomplete or invalid manifest")),
    };
    let mut extra = [0];
    if file.read(&mut extra).map_err(unavailable)? != 0 {
        return Err(corruption("trailing manifest bytes"));
    }
    if payload[0] > 3 {
        return Err(corruption("unsupported manifest flags"));
    }
    let snapshot = match payload[0] & 1 {
        0 if payload[1..17] == [0; 16] => None,
        1 => Some(payload[1..17].try_into().unwrap()),
        _ => return Err(corruption("invalid snapshot identity")),
    };
    let wal: FileId = payload[17..33].try_into().unwrap();
    let (sealed, rest) = if payload[0] & 2 != 0 {
        match payload.get(33..49) {
            Some(id) if id != wal => (Some(id.try_into().unwrap()), 49),
            _ => return Err(corruption("invalid sealed log identity")),
        }
    } else {
        (None, 33)
    };
    let runs = match payload.get(rest..) {
        None => return Err(corruption("incomplete or invalid manifest")),
        Some([]) => Vec::new(),
        Some([count, ids @ ..])
            if (1..=MAX_RUNS).contains(&usize::from(*count))
                && ids.len() == 16 * usize::from(*count) =>
        {
            let runs: Vec<FileId> = ids
                .chunks_exact(16)
                .map(|id| id.try_into().unwrap())
                .collect();
            let mut distinct = runs.clone();
            distinct.sort_unstable();
            distinct.dedup();
            if distinct.len() != runs.len() {
                return Err(corruption("repeated run identity"));
            }
            runs
        }
        Some(_) => return Err(corruption("invalid run identity")),
    };
    Ok(Manifest {
        snapshot,
        wal,
        sealed,
        runs,
    })
}

/// The records of the sealed log, if any, then of the current one.
fn read_logs(
    fs: &dyn FileSystem,
    directory: &Path,
    manifest: &Manifest,
    key: &[u8; 32],
) -> Result<Vec<Vec<u8>>, StorageError> {
    let mut records = Vec::new();
    for id in manifest.sealed.iter().chain([&manifest.wal]) {
        records.extend(read_records(
            fs,
            &wal_path(directory, *id),
            WAL_MAGIC,
            *id,
            key,
            MAX_BATCH_BYTES as u64,
            true,
        )?);
    }
    ungroup(records)
}

fn copy_synced(fs: &dyn FileSystem, source: &Path, destination: &Path) -> Result<(), StorageError> {
    let mut input = fs.open(source).map_err(unavailable)?;
    let mut output = create_private(fs, destination)?;
    io::copy(&mut input, &mut output).map_err(unavailable)?;
    output.sync_all().map_err(unavailable)
}

fn sync_directory(fs: &dyn FileSystem, directory: &Path) -> Result<(), StorageError> {
    fs.sync_dir(directory).map_err(unavailable)?;
    #[cfg(test)]
    DIRECTORY_SYNCS.with(|paths| paths.borrow_mut().push(directory.to_path_buf()));
    Ok(())
}

#[cfg(test)]
thread_local! {
    static DIRECTORY_SYNCS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn hex(id: FileId) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

fn file_name(id: FileId, extension: &str) -> String {
    format!("{}.{}", hex(id), extension)
}

fn wal_path(directory: &Path, id: FileId) -> PathBuf {
    directory.join("wal").join(file_name(id, "log"))
}

fn run_path(directory: &Path, id: FileId) -> PathBuf {
    directory.join("runs").join(file_name(id, "sst"))
}

fn corruption(message: &str) -> StorageError {
    StorageError::Corruption(message.to_owned())
}

fn unavailable_message(message: &str) -> StorageError {
    StorageError::Unavailable(message.to_owned())
}

fn unavailable(error: io::Error) -> StorageError {
    // ErrorKind is useful operational metadata and never embeds a payload/path.
    unavailable_message(&format!("I/O {:?}", error.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::{Seek, SeekFrom};
    use tempfile::TempDir;

    const KEY: [u8; 32] = [17; 32];

    /// The cipher is the standard one whichever ChaCha20 backend the build selects (NEON on
    /// aarch64 through `.cargo/config.toml`): RFC 8439 section 2.8.2, so runs, logs and
    /// snapshots written by any build still open.
    #[test]
    fn chacha20_poly1305_matches_rfc_8439() {
        use chacha20poly1305::{ChaCha20Poly1305, Nonce};
        let bytes = |hex: &str| -> Vec<u8> {
            let hex: String = hex.split_whitespace().collect();
            (0..hex.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect()
        };
        let key: Vec<u8> = (0x80..=0x9f).collect();
        let nonce = bytes("07000000 40414243 44454647");
        let aad = bytes("50515253 c0c1c2c3 c4c5c6c7");
        let plaintext: &[u8] = b"Ladies and Gentlemen of the class of '99: If I could offer you \
only one tip for the future, sunscreen would be it.";
        let expected = bytes(
            "d31a8d34648e60db7b86afbc53ef7ec2 a4aded51296e08fea9e2b5a736ee62d6
             3dbea45e8ca9671282fafb69da92728b 1a71de0a9e060b2905d6a5b67ecd3b36
             92ddbd7f2d778b8c9803aee328091b58 fab324e4fad675945585808b4831d7bc
             3ff4def08e4b7a9de576d26586cec64b 6116
             1ae10b594f09e26a7e902ecbd0600691",
        );
        let cipher = ChaCha20Poly1305::new(key.as_slice().into());
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .unwrap();
        assert_eq!(sealed, expected);
        // Past four blocks, where a vector backend works on several blocks at once: the
        // digest was computed with the portable backend.
        let long = vec![0u8; 64 * 16 + 5];
        let sealed = cipher
            .encrypt(Nonce::from_slice(&nonce), long.as_slice())
            .unwrap();
        let digest: String = Sha256::digest(&sealed)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            digest,
            "05c65451754f5b58d61b923b04b548632690cbd26d9b6d0272ba0075dbcfe478"
        );
    }

    fn open(directory: &TempDir) -> (Store, Recovery) {
        Store::open(directory.path().join("db"), KEY).unwrap()
    }

    fn payload(seed: u8) -> Vec<u8> {
        (0..3000u32)
            .map(|n| seed.wrapping_add((n % 251) as u8))
            .collect()
    }

    /// A closed log holding `records` payloads, its path, and each record's byte range.
    fn log(records: u8) -> (TempDir, PathBuf, Vec<(u64, u64)>) {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        let mut ranges = Vec::new();
        for seed in 0..records {
            let start = store.wal_end;
            store.append(&payload(seed)).unwrap();
            ranges.push((start, store.wal_end));
        }
        let path = wal_path(&store.directory, store.manifest.wal);
        (directory, path, ranges)
    }

    fn edit(path: &Path, change: impl FnOnce(&mut Vec<u8>)) {
        let mut bytes = fs::read(path).unwrap();
        change(&mut bytes);
        fs::write(path, bytes).unwrap();
    }

    fn reopen(directory: &TempDir) -> Result<Vec<Vec<u8>>, StorageError> {
        Store::open(directory.path().join("db"), KEY).map(|(_, recovery)| recovery.batches)
    }

    /// Aligned sectors that start inside `range`.
    fn sectors((start, end): (u64, u64)) -> impl Iterator<Item = usize> {
        (start.div_ceil(SECTOR)..end.div_ceil(SECTOR)).map(|sector| (sector * SECTOR) as usize)
    }

    #[test]
    fn the_log_is_preallocated_and_grows_in_zero_filled_extents() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        let path = wal_path(&store.directory, store.manifest.wal);
        let length = |path: &Path| fs::metadata(path).unwrap().len();
        assert_eq!(length(&path), store.wal_len);
        assert!(store.wal_len >= LOG_EXTENT_MIN);
        let first = store.wal_len;
        let block = vec![9; 8192];
        for _ in 0..300 {
            store.append(&block).unwrap();
            assert_eq!(
                length(&path),
                store.wal_len,
                "a commit never changes the length itself"
            );
            assert!(store.wal_end <= store.wal_len);
        }
        assert!(store.wal_len > first);
        let large = vec![3; 3 * LOG_EXTENT_MIN as usize + 17];
        store.append(&large).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert!(
            bytes[store.wal_end as usize..]
                .iter()
                .all(|byte| *byte == 0)
        );
        drop(store);
        let batches = reopen(&directory).unwrap();
        assert_eq!(batches.len(), 301);
        assert!(batches[..300].iter().all(|batch| *batch == block));
        assert_eq!(batches[300], large);
    }

    #[test]
    fn a_full_device_or_a_stop_while_extending_the_log_loses_nothing_acknowledged() {
        // Records large enough that the fourth no longer fits the first extent.
        let block = vec![5; 300 * 1024];
        let fill = |store: &mut Store| {
            for _ in 0..3 {
                store.append(&block).unwrap();
            }
            assert!(store.wal_end + block.len() as u64 > store.wal_len);
        };

        // The device fills up partway through the zero-fill: the commit is refused, the
        // writer stays usable, and a retry extends the log and commits.
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        fill(&mut store);
        let (end, length, sequence) = (store.wal_end, store.wal_len, store.sequence);
        store.set_fault(Some(FaultPoint::ExtensionFull));
        assert!(matches!(
            store.append(&block),
            Err(StorageError::Unavailable(_))
        ));
        assert!(!store.is_poisoned());
        assert_eq!(
            (store.wal_end, store.wal_len, store.sequence),
            (end, length, sequence)
        );
        store.append(&block).unwrap();
        store.append(b"after").unwrap();
        drop(store);
        let batches = reopen(&directory).unwrap();
        assert_eq!(batches.len(), 5);
        assert!(batches[..4].iter().all(|batch| *batch == block));
        assert_eq!(batches[4], b"after");

        // The same refusal followed by a restart instead of a retry.
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        fill(&mut store);
        store.set_fault(Some(FaultPoint::ExtensionFull));
        assert!(store.append(&block).is_err());
        drop(store);
        assert_eq!(reopen(&directory).unwrap().len(), 3);

        // The process stops after the new extent is synced and before the record is
        // written: the outcome is unknown to the caller and the record is absent.
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        fill(&mut store);
        store.set_fault(Some(FaultPoint::AfterExtension));
        assert!(matches!(
            store.append(&block),
            Err(StorageError::CommitUnknown)
        ));
        assert!(store.is_poisoned());
        assert!(matches!(
            store.append(b"forbidden"),
            Err(StorageError::CommitUnknown)
        ));
        drop(store);
        let batches = reopen(&directory).unwrap();
        assert_eq!(batches.len(), 3);
        assert!(batches.iter().all(|batch| *batch == block));
    }

    #[test]
    fn a_final_record_missing_sectors_or_cut_short_is_dropped_alone() {
        // Recovery cannot tell these states from an unsynced write that only partly reached
        // the disk, so the record is treated as never acknowledged. Earlier records stay.
        let (_, _, ranges) = log(2);
        let final_record = ranges[1];
        for sector in sectors(final_record) {
            let (directory, path, _) = log(2);
            edit(&path, |bytes| {
                bytes[sector..sector + SECTOR as usize].fill(0)
            });
            assert_eq!(reopen(&directory).unwrap(), [payload(0)], "sector {sector}");
        }
        let (start, end) = (final_record.0 as usize, final_record.1 as usize);
        let cuts = sectors(final_record).chain([
            start,
            start + 30,       // inside BEGIN
            start + 77,       // exactly after BEGIN
            start + 77 + 100, // inside the CHUNK frame
            end - 77 + 10,    // inside COMMIT
            end - 17,         // all of COMMIT but its tag
        ]);
        for cut in cuts {
            let (directory, path, _) = log(2);
            edit(&path, |bytes| bytes[cut..end].fill(0));
            assert_eq!(reopen(&directory).unwrap(), [payload(0)], "cut {cut}");
        }
        // Two sectors missing out of order: the first is on disk, a later one is not.
        let (directory, path, _) = log(2);
        let missing: Vec<_> = sectors(final_record).collect();
        edit(&path, |bytes| {
            for sector in [missing[0], missing[2]] {
                bytes[sector..sector + SECTOR as usize].fill(0);
            }
        });
        assert_eq!(reopen(&directory).unwrap(), [payload(0)]);
    }

    #[test]
    fn a_changed_byte_in_any_record_refuses_to_open() {
        let (_, _, ranges) = log(2);
        for (start, end) in ranges {
            let offsets = (start..end)
                .step_by(97)
                .chain([end - 17, end - 16, end - 1]);
            for offset in offsets {
                let (directory, path, _) = log(2);
                edit(&path, |bytes| bytes[offset as usize] ^= 0x40);
                assert!(
                    matches!(reopen(&directory), Err(StorageError::Corruption(_))),
                    "offset {offset}"
                );
            }
        }
    }

    #[test]
    fn a_missing_sector_followed_by_a_later_record_refuses_to_open() {
        let (_, _, ranges) = log(3);
        // Every sector that starts in the first or second record; the last of each may run
        // into the record after it.
        for record in &ranges[..2] {
            for sector in sectors(*record) {
                let (directory, path, _) = log(3);
                edit(&path, |bytes| {
                    bytes[sector..sector + SECTOR as usize].fill(0)
                });
                assert!(
                    matches!(reopen(&directory), Err(StorageError::Corruption(_))),
                    "sector {sector}"
                );
            }
        }
        // A frame of an acknowledged record copied over the padding is not a torn tail.
        let (directory, path, ranges) = log(2);
        edit(&path, |bytes| {
            let (start, end) = (ranges[0].0 as usize, ranges[0].1 as usize);
            let copy = bytes[start..end].to_vec();
            let target = ranges[1].1 as usize + 4096;
            bytes[target..target + copy.len()].copy_from_slice(&copy);
        });
        assert!(matches!(
            reopen(&directory),
            Err(StorageError::Corruption(_))
        ));
    }

    #[test]
    fn a_log_without_padding_from_before_preallocation_still_recovers() {
        let (directory, path, ranges) = log(2);
        edit(&path, |bytes| bytes.truncate(ranges[1].1 as usize));
        assert_eq!(reopen(&directory).unwrap(), [payload(0), payload(1)]);
        let (directory, path, ranges) = log(2);
        edit(&path, |bytes| bytes.truncate(ranges[1].1 as usize - 5));
        assert_eq!(reopen(&directory).unwrap(), [payload(0)]);
    }

    #[test]
    fn streamed_snapshot_keeps_frame_memory_bounded_and_recovers_existing_format() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        let payload = vec![57; CHUNK_BYTES * 11 + 137];
        store
            .checkpoint_with(|writer| {
                for chunk in payload.chunks(7919) {
                    writer.write_all(chunk)?;
                }
                Ok(())
            })
            .unwrap();
        let snapshot_id = store.manifest.snapshot.unwrap();
        let mut reader = SnapshotReader::open(
            &RealFs,
            &run_path(&store.directory, snapshot_id),
            snapshot_id,
            KEY,
        )
        .unwrap();
        let mut block = [0; 7919];
        while reader.read(&mut block).unwrap() != 0 {
            assert!(reader.chunk.capacity() <= CHUNK_BYTES + TAG_BYTES);
        }
        assert!(reader.complete);
        assert_eq!(
            read_records(
                &RealFs,
                &run_path(&store.directory, snapshot_id),
                RUN_MAGIC,
                snapshot_id,
                &KEY,
                MAX_SNAPSHOT_BYTES,
                false
            )
            .unwrap()
            .as_slice(),
            std::slice::from_ref(&payload)
        );
        drop(store);
        let (_, recovery) = open(&directory);
        assert_eq!(recovery.checkpoint.as_deref(), Some(payload.as_slice()));

        let mut file: FileBox = Box::new(tempfile::tempfile().unwrap());
        let mut sequence = 0;
        let mut writer = SnapshotWriter {
            file: &mut file,
            id: [3; 16],
            key: &[7; 32],
            sequence: &mut sequence,
            buffer: Vec::with_capacity(CHUNK_BYTES),
            measured: RecordMeasure::new(MAX_SNAPSHOT_BYTES),
        };
        for chunk in payload.chunks(7919) {
            writer.write_all(chunk).unwrap();
            assert!(writer.buffer.len() < CHUNK_BYTES);
            assert_eq!(writer.buffer.capacity(), CHUNK_BYTES);
        }
        writer.flush().unwrap();
        assert_eq!(writer.measured.metadata(), record_metadata(&payload));
        let mut bounded = RecordMeasure::new(4);
        assert!(bounded.write_all(b"oversized").is_err());
    }

    #[test]
    fn streamed_snapshot_failure_or_changed_serializer_preserves_old_generation() {
        for fail in [true, false] {
            let directory = TempDir::new().unwrap();
            let (mut store, _) = open(&directory);
            store.append(b"acknowledged").unwrap();
            let current = fs::read(directory.path().join("db/CURRENT")).unwrap();
            let calls = std::cell::Cell::new(0);
            assert!(
                store
                    .checkpoint_with(|writer| {
                        calls.set(calls.get() + 1);
                        if calls.get() == 2 {
                            if fail {
                                return Err(io::Error::other("encoding failed"));
                            }
                            writer.write_all(b"other")
                        } else {
                            writer.write_all(b"first")
                        }
                    })
                    .is_err()
            );
            assert_eq!(
                fs::read(directory.path().join("db/CURRENT")).unwrap(),
                current
            );
            assert!(!store.is_poisoned());
            store.append(b"still writable").unwrap();
            drop(store);
            let (_, recovered) = open(&directory);
            assert!(recovered.checkpoint.is_none());
            assert_eq!(
                recovered.batches,
                [b"acknowledged".to_vec(), b"still writable".to_vec()]
            );
        }
    }

    #[test]
    fn streamed_recovery_checks_commit_even_when_decoder_stops_early() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        store.checkpoint(&vec![31; CHUNK_BYTES * 3 + 17]).unwrap();
        let path = run_path(&store.directory, store.manifest.snapshot.unwrap());
        drop(store);
        let called = std::cell::Cell::new(false);
        let decode = |reader: &mut dyn Read, _| {
            let mut byte = [0];
            reader.read_exact(&mut byte).map_err(unavailable)?;
            called.set(true);
            Ok(byte)
        };
        let (store, recovery) =
            Store::open_with_checkpoint(directory.path().join("db"), KEY, decode).unwrap();
        assert_eq!(recovery.checkpoint, Some([31]));
        assert!(called.get());
        drop(store);
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        called.set(false);
        assert!(matches!(
            Store::open_with_checkpoint(directory.path().join("db"), KEY, decode),
            Err(StorageError::Corruption(_))
        ));
        assert!(
            called.get(),
            "the valid first frame reached the decoder before the corrupt COMMIT"
        );
    }

    #[test]
    fn acknowledged_batches_and_checkpoint_recover() {
        let directory = TempDir::new().unwrap();
        let (mut store, recovery) = open(&directory);
        assert!(recovery.checkpoint.is_none());
        store.append(b"first").unwrap();
        store.append(b"second").unwrap();
        drop(store);
        let (mut store, recovery) = open(&directory);
        assert_eq!(recovery.batches, [b"first".to_vec(), b"second".to_vec()]);
        store.checkpoint(b"snapshot").unwrap();
        store.append(b"third").unwrap();
        drop(store);
        let (_, recovery) = open(&directory);
        assert_eq!(recovery.checkpoint, Some(b"snapshot".to_vec()));
        assert_eq!(recovery.batches, [b"third".to_vec()]);
    }

    #[test]
    fn append_faults_have_safe_outcomes_and_poison_ambiguous_writer() {
        for fault in [
            FaultPoint::BeforeAppend,
            FaultPoint::MidFrame,
            FaultPoint::BeforeSync,
            FaultPoint::AfterSync,
        ] {
            let directory = TempDir::new().unwrap();
            let (mut store, _) = open(&directory);
            store.append(b"acknowledged").unwrap();
            store.set_fault(Some(fault));
            assert!(store.append(b"uncertain").is_err());
            if fault == FaultPoint::BeforeAppend {
                assert!(!store.is_poisoned());
            } else {
                assert!(store.is_poisoned());
                assert!(matches!(
                    store.append(b"forbidden"),
                    Err(StorageError::CommitUnknown)
                ));
            }
            drop(store);
            let (_, recovery) = open(&directory);
            assert_eq!(recovery.batches.first().unwrap(), b"acknowledged");
            if matches!(fault, FaultPoint::BeforeAppend | FaultPoint::MidFrame) {
                assert_eq!(recovery.batches.len(), 1);
            }
            if fault == FaultPoint::AfterSync {
                assert_eq!(recovery.batches[1], b"uncertain");
            }
        }
    }

    #[test]
    fn manifest_faults_preserve_a_complete_old_or_new_generation() {
        for fault in [
            FaultPoint::BeforeManifestInstall,
            FaultPoint::AfterManifestInstall,
        ] {
            let directory = TempDir::new().unwrap();
            let (mut store, _) = open(&directory);
            store.append(b"old").unwrap();
            store.set_fault(Some(fault));
            assert!(store.checkpoint(b"new").is_err());
            drop(store);
            let (_, recovery) = open(&directory);
            if fault == FaultPoint::BeforeManifestInstall {
                assert!(recovery.checkpoint.is_none());
                assert_eq!(recovery.batches, [b"old".to_vec()]);
            } else {
                assert_eq!(recovery.checkpoint, Some(b"new".to_vec()));
                assert!(recovery.batches.is_empty());
            }
        }
    }

    #[test]
    fn exclusive_lock_and_wrong_keys_fail_closed() {
        let directory = TempDir::new().unwrap();
        let (store, _) = open(&directory);
        assert!(Store::open(directory.path().join("db"), KEY).is_err());
        drop(store);
        assert!(Store::open(directory.path().join("db"), [99; 32]).is_err());
    }

    #[test]
    fn tampered_frame_is_corruption_not_an_ignored_tail() {
        for offset_from_end in [1, 20, 50] {
            let directory = TempDir::new().unwrap();
            let (mut store, _) = open(&directory);
            store.append(b"canonical payload").unwrap();
            let path = wal_path(&store.directory, store.manifest.wal);
            // The record ends where the preallocated zeros begin, not at the end of the file.
            let position = store.wal_end - offset_from_end;
            drop(store);
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            file.seek(SeekFrom::Start(position)).unwrap();
            let mut byte = [0];
            file.read_exact(&mut byte).unwrap();
            byte[0] ^= 1;
            file.seek(SeekFrom::Start(position)).unwrap();
            file.write_all(&byte).unwrap();
            file.sync_all().unwrap();
            assert!(matches!(
                Store::open(directory.path().join("db"), KEY),
                Err(StorageError::Corruption(_))
            ));
        }
    }

    #[test]
    fn backup_is_isolated_and_key_rotation_reencrypts_active_state() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        store.checkpoint(b"original snapshot").unwrap();
        store.append(b"original batch").unwrap();
        let backup = directory.path().join("backup");
        store.backup(&backup).unwrap();
        assert!(store.backup(&backup).is_err());
        store.append(b"after backup").unwrap();
        let (_, recovery) = Store::open(&backup, KEY).unwrap();
        assert_eq!(recovery.checkpoint, Some(b"original snapshot".to_vec()));
        assert_eq!(recovery.batches, [b"original batch".to_vec()]);
        store
            .rotate_key([42; 32], b"all data under new key")
            .unwrap();
        drop(store);
        assert!(Store::open(directory.path().join("db"), KEY).is_err());
        let (_, recovery) = Store::open(directory.path().join("db"), [42; 32]).unwrap();
        assert_eq!(
            recovery.checkpoint,
            Some(b"all data under new key".to_vec())
        );
        assert!(recovery.batches.is_empty());
    }

    #[test]
    fn payload_canary_is_absent_from_every_persistent_file() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        let canary = b"secret-canary-not-visible-in-storage";
        store.append(canary).unwrap();
        store.checkpoint(canary).unwrap();
        for subdir in [
            store.directory.clone(),
            store.directory.join("runs"),
            store.directory.join("wal"),
        ] {
            for entry in fs::read_dir(subdir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() {
                    let bytes = fs::read(entry.path()).unwrap();
                    assert!(!bytes.windows(canary.len()).any(|window| window == canary));
                }
            }
        }
    }

    #[test]
    fn large_and_empty_records_roundtrip() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        let payload = vec![123; CHUNK_BYTES * 2 + 7];
        store.append(&[]).unwrap();
        store.append(&payload).unwrap();
        drop(store);
        let (_, recovery) = open(&directory);
        assert_eq!(recovery.batches, [vec![], payload]);
    }

    #[test]
    fn initialization_syncs_new_directory_entries_through_existing_ancestors() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("new-parent/nested/database");
        DIRECTORY_SYNCS.with(|paths| paths.borrow_mut().clear());
        let (_store, _) = Store::open(&path, KEY).unwrap();
        let canonical = fs::canonicalize(&path).unwrap();
        let expected = canonical
            .ancestors()
            .map(Path::to_path_buf)
            .collect::<Vec<_>>();
        let observed = DIRECTORY_SYNCS.with(|paths| paths.borrow().clone());
        assert!(
            observed.starts_with(&expected),
            "all new parent entries must persist before service starts"
        );
    }

    #[test]
    fn recovery_reserves_the_declared_non_power_of_two_snapshot_size() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        let payload = vec![57; CHUNK_BYTES * 11 + 17];
        store.checkpoint(&payload).unwrap();
        drop(store);
        let (_, recovery) = open(&directory);
        let recovered = recovery.checkpoint.unwrap();
        assert_eq!(recovered, payload);
        assert!(
            recovered.capacity() <= recovered.len() + CHUNK_BYTES,
            "recovery must not retain the next power-of-two allocation for its full lifetime"
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_backup_syncs_its_real_parent_without_changing_process_directory() {
        let directory = TempDir::new().unwrap();
        let (mut store, _) = open(&directory);
        store.append(b"committed").unwrap();
        let target = fs::canonicalize(directory.path())
            .unwrap()
            .join("relative-backup");
        let current = fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let current_parts = current.components().collect::<Vec<_>>();
        let target_parts = target.components().collect::<Vec<_>>();
        let common = current_parts
            .iter()
            .zip(&target_parts)
            .take_while(|(a, b)| a == b)
            .count();
        let mut relative = PathBuf::new();
        for _ in common..current_parts.len() {
            relative.push("..");
        }
        for component in &target_parts[common..] {
            relative.push(component.as_os_str());
        }
        assert!(relative.is_relative());
        DIRECTORY_SYNCS.with(|paths| paths.borrow_mut().clear());
        store.backup(&relative).unwrap();
        let parent = target.parent().unwrap();
        let observed = DIRECTORY_SYNCS.with(|paths| paths.borrow().clone());
        assert!(observed.iter().any(|path| path == parent));
        let (_, recovery) = Store::open(&target, KEY).unwrap();
        assert_eq!(recovery.batches, [b"committed".to_vec()]);
    }

    #[test]
    fn incomplete_database_and_backup_are_not_initialized_as_empty() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("db");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("orphan"), b"unknown history").unwrap();
        assert!(matches!(
            Store::open(&path, KEY),
            Err(StorageError::Corruption(_))
        ));
        fs::remove_file(path.join("orphan")).unwrap();
        fs::write(path.join("INCOMPLETE"), b"").unwrap();
        assert!(matches!(
            Store::open(&path, KEY),
            Err(StorageError::Corruption(_))
        ));
    }

    fn simulated() -> (SimFs, Arc<dyn FileSystem>) {
        let disk = SimFs::new();
        let shared: Arc<dyn FileSystem> = Arc::new(disk.clone());
        (disk, shared)
    }

    #[test]
    fn a_write_that_fails_partway_leaves_its_records_unsynced_and_the_store_poisoned() {
        let (disk, fs) = simulated();
        let (mut store, _) = Store::open_in(fs, "/db", KEY).unwrap();
        store.append_unsynced(b"first").unwrap();
        store.append_unsynced(b"second").unwrap();
        disk.fail_next(SimOp::Write);
        assert!(matches!(store.sync(), Err(StorageError::CommitUnknown)));
        // Group commit reads this to decide whether a batch still needs a sync: a store
        // that lost its pending payloads to a failed write must not look settled.
        assert!(store.has_unsynced());
        assert!(store.is_poisoned());
    }

    #[test]
    fn a_batch_reaches_the_log_as_one_record_and_reads_back_as_its_payloads() {
        let (disk, fs) = simulated();
        let (mut store, _) = Store::open_in(fs, "/db", KEY).unwrap();
        for payload in [b"a".as_slice(), b"bb", b"ccc"] {
            store.append_unsynced(payload).unwrap();
        }
        store.sync().unwrap();
        drop(store);
        let (_, recovery) = Store::open_in(Arc::new(disk.crash(|_, _| false)), "/db", KEY).unwrap();
        assert_eq!(
            recovery.batches,
            [b"a".to_vec(), b"bb".to_vec(), b"ccc".to_vec()]
        );
    }

    #[test]
    fn a_record_whose_first_shared_sector_never_landed_is_a_torn_tail() {
        // The second record starts at byte 511, so one byte of its first frame shares sector 0
        // with the synced record before it. A crash that loses sector 0 but lands sector 1
        // cuts the header after its first byte; that is a torn tail, not damage.
        let (disk, fs) = simulated();
        let (mut store, _) = Store::open_in(fs, "/db", KEY).unwrap();
        let first = vec![1; 511 - FILE_HEADER - 191];
        store.append(&first).unwrap();
        assert_eq!(store.logged_bytes() + FILE_HEADER as u64, 511);
        store.append_unsynced(&[2; 64]).unwrap();
        store.begin_sync().unwrap();
        drop(store);
        let after = disk.crash(|_, sector| sector >= 1);
        let (_, recovery) = Store::open_in(Arc::new(after), "/db", KEY).unwrap();
        assert_eq!(recovery.batches, [first]);
    }
}

/// A sealed log awaiting its background run checkpoint: what writing that checkpoint needs,
/// without the store.
#[derive(Clone)]
pub(crate) struct Rotation {
    fs: Arc<dyn FileSystem>,
    directory: PathBuf,
    key: [u8; 32],
    /// `Store::installs` at the rotation: a later install makes this checkpoint stale.
    generation: u64,
    sealed: FileId,
    /// The runs the generation named at the rotation, newest first.
    runs: Vec<FileId>,
}

/// The files a background checkpoint wrote: a snapshot, and a run unless nothing durable
/// changed.
pub(crate) struct Written {
    run: Option<FileId>,
    snapshot: FileId,
}

/// Runs being merged into one in the background: what writing the merged run needs,
/// without the store.
#[derive(Clone)]
pub(crate) struct Merge {
    fs: Arc<dyn FileSystem>,
    directory: PathBuf,
    key: [u8; 32],
    /// The runs merged, newest first, consecutive in the generation.
    ids: Vec<FileId>,
}

impl Merge {
    /// Writes `entries` (in key order) as the merged run, synced, under `merge/`, where a
    /// checkpoint's sweep of `runs/` never sees it, until `Store::install_merge` moves it.
    pub(crate) fn write(
        &self,
        entries: impl IntoIterator<Item = Result<runs::Entry, StorageError>>,
    ) -> Result<FileId, StorageError> {
        runs::write_run(&*self.fs, &self.directory.join("merge"), &self.key, entries)
    }
}

impl Rotation {
    /// Writes `entries` (in key order) as a run and a snapshot from `write`, both synced.
    pub(crate) fn write(
        &self,
        entries: impl IntoIterator<Item = Result<runs::Entry, StorageError>>,
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
    ) -> Result<Written, StorageError> {
        let run = runs::write_run(&*self.fs, &self.directory.join("runs"), &self.key, entries)?;
        Ok(Written {
            run: Some(run),
            snapshot: write_snapshot(&*self.fs, &self.directory, &self.key, &write)?,
        })
    }

    /// Writes only a snapshot from `write`, synced.
    pub(crate) fn write_snapshot(
        &self,
        write: impl Fn(&mut dyn Write) -> io::Result<()>,
    ) -> Result<Written, StorageError> {
        Ok(Written {
            run: None,
            snapshot: write_snapshot(&*self.fs, &self.directory, &self.key, &write)?,
        })
    }
}

/// Writes a snapshot file from `write` under `key` and syncs it and its directory.
fn write_snapshot(
    fs: &dyn FileSystem,
    directory: &Path,
    key: &[u8; 32],
    write: &dyn Fn(&mut dyn Write) -> io::Result<()>,
) -> Result<FileId, StorageError> {
    // Validate and hash before creating the file; serialize again into bounded frames.
    let mut measured = RecordMeasure::new(MAX_SNAPSHOT_BYTES);
    write(&mut measured).map_err(unavailable)?;
    let metadata = measured.metadata();
    let (snapshot_id, mut snapshot) =
        create_data_file(fs, &directory.join("runs"), "sst", RUN_MAGIC)?;
    let mut sequence = 0;
    write_frame(
        &mut snapshot,
        RUN_MAGIC,
        snapshot_id,
        key,
        &mut sequence,
        BEGIN,
        &metadata,
    )?;
    let mut output = SnapshotWriter {
        file: &mut snapshot,
        id: snapshot_id,
        key,
        sequence: &mut sequence,
        buffer: Vec::with_capacity(CHUNK_BYTES),
        measured: RecordMeasure::new(MAX_SNAPSHOT_BYTES),
    };
    write(&mut output).map_err(unavailable)?;
    output.flush().map_err(unavailable)?;
    if output.measured.metadata() != metadata {
        return Err(unavailable_message("snapshot changed during encoding"));
    }
    write_frame(
        &mut snapshot,
        RUN_MAGIC,
        snapshot_id,
        key,
        &mut sequence,
        COMMIT,
        &metadata,
    )?;
    snapshot.sync_all().map_err(unavailable)?;
    sync_directory(fs, &directory.join("runs"))?;
    Ok(snapshot_id)
}
