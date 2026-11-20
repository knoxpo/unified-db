//! Experimental encrypted, bounded persistence for normalized core batches.
//!
//! The caller owns transaction semantics. This module never interprets rows or
//! reruns user logic; only complete authenticated commit records are recovered.

use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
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
const BEGIN: u8 = 1;
const CHUNK: u8 = 2;
const COMMIT: u8 = 3;
const MANIFEST: u8 = 4;
type FileId = [u8; 16];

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

/// Deterministic storage fault hooks. They do not bypass authentication or reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    BeforeAppend,
    MidFrame,
    BeforeSync,
    AfterSync,
    BeforeManifestInstall,
    AfterManifestInstall,
}

#[derive(Clone, Copy)]
struct Manifest {
    snapshot: Option<FileId>,
    wal: FileId,
}

pub struct Store {
    directory: PathBuf,
    key: [u8; 32],
    _lock: File,
    manifest: Manifest,
    wal: File,
    sequence: u64,
    poisoned: bool,
    fault: Option<FaultPoint>,
}

impl Store {
    pub fn open(path: impl AsRef<Path>, key: [u8; 32]) -> Result<(Self, Recovery), StorageError> {
        let directory = create_directory_tree(path.as_ref())?;
        let lock = open_lock(&directory.join("LOCK"))?;
        lock.try_lock_exclusive()
            .map_err(|_| unavailable_message("database directory is already locked"))?;
        if directory.join("INCOMPLETE").exists() {
            return Err(corruption("incomplete backup"));
        }
        let current = directory.join("CURRENT");
        let (manifest, recovery) = if current.exists() {
            let manifest = read_manifest(&current, &key)?;
            let checkpoint = match manifest.snapshot {
                Some(id) => {
                    let mut records = read_records(
                        &run_path(&directory, id),
                        RUN_MAGIC,
                        id,
                        &key,
                        MAX_SNAPSHOT_BYTES,
                        false,
                    )?;
                    if records.len() != 1 {
                        return Err(corruption("snapshot requires exactly one complete record"));
                    }
                    Some(records.remove(0))
                }
                None => None,
            };
            let batches = read_records(
                &wal_path(&directory, manifest.wal),
                WAL_MAGIC,
                manifest.wal,
                &key,
                MAX_BATCH_BYTES as u64,
                true,
            )?;
            (
                manifest,
                Recovery {
                    checkpoint,
                    batches,
                },
            )
        } else {
            for entry in fs::read_dir(&directory).map_err(unavailable)? {
                if entry.map_err(unavailable)?.file_name() != "LOCK" {
                    return Err(corruption(
                        "missing CURRENT in a nonempty database directory",
                    ));
                }
            }
            (
                Manifest {
                    snapshot: None,
                    wal: [0; 16],
                },
                Recovery::default(),
            )
        };
        prepare_directories(&directory)?;
        // shortcut: rewrite the recovered WAL on open to obtain a fresh nonce
        // namespace; replace this when segmented logs need bounded startup I/O.
        let (wal_id, mut wal) = create_data_file(&directory.join("wal"), "log", WAL_MAGIC)?;
        let mut sequence = 0;
        for batch in &recovery.batches {
            write_record(&mut wal, WAL_MAGIC, wal_id, &key, &mut sequence, batch)?;
        }
        wal.sync_all().map_err(unavailable)?;
        sync_directory(&directory.join("wal"))?;
        let manifest = Manifest {
            wal: wal_id,
            ..manifest
        };
        install_manifest(&directory, manifest, &key)?;
        let store = Self {
            directory,
            key,
            _lock: lock,
            manifest,
            wal,
            sequence,
            poisoned: false,
            fault: None,
        };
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

    pub fn append(&mut self, payload: &[u8]) -> Result<(), StorageError> {
        self.require_healthy()?;
        if payload.len() > MAX_BATCH_BYTES {
            return Err(unavailable_message("batch exceeds storage limit"));
        }
        if self.take_fault(FaultPoint::BeforeAppend) {
            return Err(unavailable_message("injected before append"));
        }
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
        if write_record(
            &mut self.wal,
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
        if self.take_fault(FaultPoint::BeforeSync) {
            return self.unknown();
        }
        if self.wal.sync_all().is_err() {
            return self.unknown();
        }
        if self.take_fault(FaultPoint::AfterSync) {
            return self.unknown();
        }
        Ok(())
    }

    pub fn checkpoint(&mut self, payload: &[u8]) -> Result<(), StorageError> {
        self.require_healthy()?;
        self.install_snapshot(payload, self.key)
    }

    pub fn rotate_key(&mut self, new_key: [u8; 32], snapshot: &[u8]) -> Result<(), StorageError> {
        self.require_healthy()?;
        self.install_snapshot(snapshot, new_key)
    }

    pub fn backup(&mut self, destination: &Path) -> Result<(), StorageError> {
        self.require_healthy()?;
        if destination.exists() {
            return Err(unavailable_message("backup destination already exists"));
        }
        self.wal.sync_all().map_err(unavailable)?;
        fs::create_dir(destination).map_err(unavailable)?;
        let destination = fs::canonicalize(destination).map_err(unavailable)?;
        let marker = create_private(&destination.join("INCOMPLETE"))?;
        marker.sync_all().map_err(unavailable)?;
        prepare_directories(&destination)?;
        copy_synced(
            &wal_path(&self.directory, self.manifest.wal),
            &wal_path(&destination, self.manifest.wal),
        )?;
        if let Some(id) = self.manifest.snapshot {
            copy_synced(&run_path(&self.directory, id), &run_path(&destination, id))?;
        }
        copy_synced(
            &self.directory.join("CURRENT"),
            &destination.join("CURRENT"),
        )?;
        sync_directory(&destination.join("wal"))?;
        sync_directory(&destination.join("runs"))?;
        sync_directory(&destination)?;
        fs::remove_file(destination.join("INCOMPLETE")).map_err(unavailable)?;
        sync_directory_chain(&destination)?;
        Ok(())
    }

    fn install_snapshot(&mut self, payload: &[u8], key: [u8; 32]) -> Result<(), StorageError> {
        if payload.len() as u64 > MAX_SNAPSHOT_BYTES {
            return Err(unavailable_message("snapshot exceeds storage limit"));
        }
        let (snapshot_id, mut snapshot) =
            create_data_file(&self.directory.join("runs"), "sst", RUN_MAGIC)?;
        write_record(&mut snapshot, RUN_MAGIC, snapshot_id, &key, &mut 0, payload)?;
        snapshot.sync_all().map_err(unavailable)?;
        sync_directory(&self.directory.join("runs"))?;
        let (wal_id, wal) = create_data_file(&self.directory.join("wal"), "log", WAL_MAGIC)?;
        wal.sync_all().map_err(unavailable)?;
        sync_directory(&self.directory.join("wal"))?;
        let manifest = Manifest {
            snapshot: Some(snapshot_id),
            wal: wal_id,
        };
        if self.take_fault(FaultPoint::BeforeManifestInstall) {
            return Err(unavailable_message("injected before manifest installation"));
        }
        if install_manifest(&self.directory, manifest, &key).is_err() {
            return self.unknown();
        }
        if self.take_fault(FaultPoint::AfterManifestInstall) {
            return self.unknown();
        }
        self.wal = wal;
        self.sequence = 0;
        self.manifest = manifest;
        self.key = key;
        self.clean_obsolete_files();
        Ok(())
    }

    fn clean_obsolete_files(&self) {
        for (subdir, keep) in [
            ("wal", Some(file_name(self.manifest.wal, "log"))),
            (
                "runs",
                self.manifest.snapshot.map(|id| file_name(id, "sst")),
            ),
        ] {
            if let Ok(entries) = fs::read_dir(self.directory.join(subdir)) {
                for entry in entries.flatten() {
                    if keep.as_deref() != entry.file_name().to_str() {
                        let _ = fs::remove_file(entry.path());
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

fn prepare_directories(directory: &Path) -> Result<(), StorageError> {
    for name in ["wal", "runs"] {
        fs::create_dir_all(directory.join(name)).map_err(unavailable)?;
    }
    sync_directory(directory)
}

fn create_directory_tree(directory: &Path) -> Result<PathBuf, StorageError> {
    fs::create_dir_all(directory).map_err(unavailable)?;
    let directory = fs::canonicalize(directory).map_err(unavailable)?;
    // Persist every parent entry, including ancestors left by an interrupted
    // initialization. Canonicalization keeps relative paths on their real tree.
    sync_directory_chain(&directory)?;
    Ok(directory)
}

fn sync_directory_chain(directory: &Path) -> Result<(), StorageError> {
    for ancestor in directory.ancestors() {
        sync_directory(ancestor)?;
    }
    Ok(())
}

fn open_lock(path: &Path) -> Result<File, StorageError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(unavailable)
}

fn create_private(path: &Path) -> Result<File, StorageError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(unavailable)
}

fn random_id() -> Result<FileId, StorageError> {
    let mut id = [0; 16];
    getrandom::getrandom(&mut id).map_err(|_| unavailable_message("entropy unavailable"))?;
    Ok(id)
}

fn create_data_file(
    directory: &Path,
    extension: &str,
    magic: &[u8; 8],
) -> Result<(FileId, File), StorageError> {
    for _ in 0..8 {
        let id = random_id()?;
        let path = directory.join(file_name(id, extension));
        if path.exists() {
            continue;
        }
        let mut file = create_private(&path)?;
        file.write_all(&file_header(magic, id))
            .map_err(unavailable)?;
        return Ok((id, file));
    }
    Err(unavailable_message(
        "could not allocate a unique file identity",
    ))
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
    file: &mut File,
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
    file: &mut File,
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

fn read_frame(
    file: &mut File,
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

fn open_data_file(path: &Path, magic: &[u8; 8], id: FileId) -> Result<File, StorageError> {
    let mut file = File::open(path).map_err(unavailable)?;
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
    path: &Path,
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    max_payload: u64,
    allow_incomplete: bool,
) -> Result<Vec<Vec<u8>>, StorageError> {
    let mut file = open_data_file(path, magic, id)?;
    let file_size = file.metadata().map_err(unavailable)?.len();
    let mut sequence = 0;
    let mut records = Vec::new();
    let mut pending: Option<([u8; 40], Vec<u8>)> = None;
    loop {
        let (kind, plaintext) = match read_frame(&mut file, magic, id, key, sequence)? {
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
            }
            _ => return Err(corruption("unknown required frame kind")),
        }
    }
    Ok(records)
}

fn install_manifest(
    directory: &Path,
    manifest: Manifest,
    key: &[u8; 32],
) -> Result<(), StorageError> {
    let id = random_id()?;
    let temporary = directory.join(format!("CURRENT-{}", hex(id)));
    let mut file = create_private(&temporary)?;
    file.write_all(&file_header(CURRENT_MAGIC, id))
        .map_err(unavailable)?;
    let mut payload = [0; 33];
    payload[0] = u8::from(manifest.snapshot.is_some());
    payload[1..17].copy_from_slice(&manifest.snapshot.unwrap_or([0; 16]));
    payload[17..].copy_from_slice(&manifest.wal);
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
    fs::rename(&temporary, directory.join("CURRENT")).map_err(unavailable)?;
    sync_directory(directory)
}

fn read_manifest(path: &Path, key: &[u8; 32]) -> Result<Manifest, StorageError> {
    let mut file = File::open(path).map_err(unavailable)?;
    let mut header = [0; FILE_HEADER];
    file.read_exact(&mut header)
        .map_err(|_| corruption("truncated manifest header"))?;
    if &header[..8] != CURRENT_MAGIC {
        return Err(corruption("unsupported manifest version"));
    }
    let id = header[8..].try_into().unwrap();
    let payload = match read_frame(&mut file, CURRENT_MAGIC, id, key, 0)? {
        FrameRead::Frame(MANIFEST, payload) if payload.len() == 33 => payload,
        _ => return Err(corruption("incomplete or invalid manifest")),
    };
    let mut extra = [0];
    if file.read(&mut extra).map_err(unavailable)? != 0 {
        return Err(corruption("trailing manifest bytes"));
    }
    let snapshot = match payload[0] {
        0 if payload[1..17] == [0; 16] => None,
        1 => Some(payload[1..17].try_into().unwrap()),
        _ => return Err(corruption("invalid snapshot identity")),
    };
    Ok(Manifest {
        snapshot,
        wal: payload[17..].try_into().unwrap(),
    })
}

fn copy_synced(source: &Path, destination: &Path) -> Result<(), StorageError> {
    let mut input = File::open(source).map_err(unavailable)?;
    let mut output = create_private(destination)?;
    io::copy(&mut input, &mut output).map_err(unavailable)?;
    output.sync_all().map_err(unavailable)
}

fn sync_directory(directory: &Path) -> Result<(), StorageError> {
    File::open(directory)
        .and_then(|file| file.sync_all())
        .map_err(unavailable)?;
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
    use std::io::{Seek, SeekFrom};
    use tempfile::TempDir;

    const KEY: [u8; 32] = [17; 32];

    fn open(directory: &TempDir) -> (Store, Recovery) {
        Store::open(directory.path().join("db"), KEY).unwrap()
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
            drop(store);
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            file.seek(SeekFrom::End(-offset_from_end)).unwrap();
            let mut byte = [0];
            file.read_exact(&mut byte).unwrap();
            byte[0] ^= 1;
            file.seek(SeekFrom::End(-offset_from_end)).unwrap();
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
}
