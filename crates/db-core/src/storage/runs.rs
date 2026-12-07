//! Sorted runs: immutable files of records in key order, for data that does not fit in memory.
//!
//! A run is written once and never changed. Its layout, every part encrypted and authenticated
//! with the store's frame format (nonce = file id and frame sequence):
//!
//! ```text
//! header | block frames, with a partition after every PARTITION_BLOCKS blocks ...
//!        | top-level index frames | footer frame (sequence u64::MAX)
//! ```
//!
//! A block holds about `BLOCK_BYTES` of entries in key order; one larger than a frame spans
//! several frames. A partition indexes its blocks (first key, file offset, first frame
//! sequence and frame count) and holds a bloom filter over their keys, so a point lookup
//! skips a run that cannot hold the key and reads at most one block per run. A key with a
//! NUL byte also files its part before the NUL, its group, so a lookup of a whole group (an
//! index entry and every record holding it) skips runs too. An entry is a value or a
//! tombstone; a newer run's tombstone hides an older run's value.
//!
//! Memory: an open run holds only the top-level index, one first key per partition (about
//! 1 MiB of entries). Partitions are read on demand into one cache shared by every run and
//! bounded by its share of `Limits::memory_bytes`, so memory does not grow with the data. Runs written
//! before partitions (`UDBSST02`) keep their whole index and filter in memory, as before.
//!
//! Decoded blocks a point lookup reads stay in a second shared cache, bounded by its share
//! (`Budget::block_cache`); range reads use it but never fill it, except the first blocks of
//! one group (`Run::group_range`), which queries read repeatedly.

use super::*;

const RUN2_MAGIC: &[u8; 8] = b"UDBSST02";
const RUN3_MAGIC: &[u8; 8] = b"UDBSST03";
/// Target plaintext bytes per block.
const BLOCK_BYTES: usize = 16 * 1024;
/// Blocks per partition: about 1 MiB of entries, and a partition of about 30 KiB.
const PARTITION_BLOCKS: usize = 64;
/// Decoded partitions kept in memory across every open run, at the default budget.
#[cfg(test)]
const PARTITION_CACHE_BYTES: usize = 16 << 20;
/// Bloom filter bits per key and probes; about 1 % false positives.
const BLOOM_BITS_PER_KEY: usize = 10;
const BLOOM_PROBES: u64 = 7;
const FOOTER_SEQUENCE: u64 = u64::MAX;
const FOOTER_BYTES: usize = 8 + 8 + 4 + 8;
/// Frame kinds inside a run.
const BLOCK: u8 = 5;
const INDEX: u8 = 6;
const FOOTER: u8 = 7;
const PARTITION: u8 = 8;

/// One entry: `None` is a tombstone.
pub(crate) type Entry = (String, Option<Vec<u8>>);

/// Where an encrypted section (a block or a partition) lies in the file.
#[derive(Debug, Clone)]
struct Section {
    first_key: String,
    offset: u64,
    bytes: u64,
    first_sequence: u64,
    frames: u32,
}

/// A partition: its blocks and the filter over their keys and groups.
struct Partition {
    blocks: Vec<Section>,
    bloom: Vec<u8>,
    /// Bits of `bloom` in use.
    bloom_bits: u64,
}

impl Partition {
    /// What the cache charges for it.
    fn size(&self) -> usize {
        self.bloom.len()
            + self
                .blocks
                .iter()
                .map(|b| b.first_key.len() + std::mem::size_of::<Section>())
                .sum::<usize>()
    }
    fn may_hold(&self, key: &str) -> bool {
        let hashes = hashes(key.as_bytes());
        probes(hashes, self.bloom_bits)
            .all(|bit| self.bloom[(bit / 8) as usize] & (1 << (bit % 8)) != 0)
    }
    /// The block that would hold `key`: the last whose first key is not greater.
    fn block_for(&self, key: &str) -> Option<usize> {
        let after = self.blocks.partition_point(|b| b.first_key.as_str() <= key);
        after.checked_sub(1)
    }
}

/// What a cache charges for a value it holds.
trait Charged {
    fn charge(&self) -> usize;
}

impl Charged for Partition {
    fn charge(&self) -> usize {
        self.size()
    }
}

/// A decoded block: its entries in key order.
type Block = Vec<Entry>;

impl Charged for Block {
    fn charge(&self) -> usize {
        self.iter()
            .map(|(key, value)| {
                std::mem::size_of::<Entry>() + key.len() + value.as_ref().map_or(0, Vec::len)
            })
            .sum()
    }
}

/// Decoded parts of every open run, least recently used dropped first beyond `budget`.
/// Keyed by the open run's own `instance` and a position in it, never by file identity: two
/// open runs can share a file id (a database and a backup of it, or a planted copy), and one
/// must never read the other's index, filter or entries.
struct Cache<V> {
    held: std::collections::HashMap<(u64, u64), (Arc<V>, u64)>,
    /// Keys by last use, oldest first.
    by_use: std::collections::BTreeMap<u64, (u64, u64)>,
    bytes: usize,
    tick: u64,
    budget: usize,
}

/// Numbers open runs for the caches.
static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Partitions, keyed by their index in the run.
static PARTITIONS: std::sync::LazyLock<std::sync::Mutex<Cache<Partition>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(Cache::new(
            crate::Limits::default().budget().partition_cache,
        ))
    });

/// Blocks, keyed by their offset in the run.
static BLOCKS: std::sync::LazyLock<std::sync::Mutex<Cache<Block>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(Cache::new(crate::Limits::default().budget().block_cache))
    });

/// Sets both caches' budgets, dropping the least recently used beyond them now. The caches
/// serve every database in the process.
/// ponytail: the last database to set its limits sets them for all; one process budget is
/// the upgrade if databases with different budgets share a process.
pub(crate) fn set_cache_budgets(budget: &crate::Budget) {
    if let Ok(mut cache) = PARTITIONS.lock() {
        cache.budget = budget.partition_cache;
        cache.trim();
    }
    if let Ok(mut cache) = BLOCKS.lock() {
        cache.budget = budget.block_cache;
        cache.trim();
    }
}

impl<V: Charged> Cache<V> {
    fn new(budget: usize) -> Self {
        Self {
            held: std::collections::HashMap::new(),
            by_use: std::collections::BTreeMap::new(),
            bytes: 0,
            tick: 0,
            budget,
        }
    }
    /// Drops everything of the open run `instance`.
    fn forget(&mut self, instance: u64) {
        let bytes = &mut self.bytes;
        self.held.retain(|(run, _), (value, _)| {
            let keep = *run != instance;
            if !keep {
                *bytes -= value.charge();
            }
            keep
        });
        self.by_use.retain(|_, (run, _)| *run != instance);
    }
    fn get(&mut self, at: (u64, u64)) -> Option<Arc<V>> {
        let (value, used) = self.held.get_mut(&at)?;
        self.by_use.remove(used);
        self.tick += 1;
        *used = self.tick;
        self.by_use.insert(self.tick, at);
        Some(value.clone())
    }
    fn put(&mut self, at: (u64, u64), value: Arc<V>) {
        // A decoded part may exceed the entire cache budget. Serve it to the caller
        // without retaining it or evicting the useful working set.
        if value.charge() > self.budget {
            return;
        }
        self.tick += 1;
        self.bytes += value.charge();
        if let Some((old, used)) = self.held.insert(at, (value, self.tick)) {
            self.bytes -= old.charge();
            self.by_use.remove(&used);
        }
        self.by_use.insert(self.tick, at);
        self.trim();
    }
    /// Drops the least recently used beyond the budget.
    fn trim(&mut self) {
        while self.bytes > self.budget {
            let Some((_, oldest)) = self.by_use.pop_first() else {
                break;
            };
            if let Some((old, _)) = self.held.remove(&oldest) {
                self.bytes -= old.charge();
            }
        }
    }
}

/// An open run: its top-level index in memory, its partitions and blocks on disk.
pub(crate) struct Run {
    /// Held open for the run's life: a run replaced by a checkpoint stays readable to the
    /// snapshots that still name it. Sections are read by position, so readers never share a
    /// cursor.
    file: FileBox,
    id: FileId,
    key: [u8; 32],
    magic: &'static [u8; 8],
    partitions: Vec<Section>,
    /// A run written before partitions: its one partition, held for the run's life.
    pinned: Option<Arc<Partition>>,
    /// Unique to this open run, for the caches.
    instance: u64,
    entries: u64,
}

/// A closed run's partitions and blocks leave the caches with it.
impl Drop for Run {
    fn drop(&mut self) {
        if let Ok(mut cache) = PARTITIONS.lock() {
            cache.forget(self.instance);
        }
        if let Ok(mut cache) = BLOCKS.lock() {
            cache.forget(self.instance);
        }
    }
}

fn fnv(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn hashes(key: &[u8]) -> (u64, u64) {
    (fnv(key, 0), fnv(key, 0x9e37_79b9_7f4a_7c15) | 1)
}

/// Bit positions for a key's `hashes` in a filter of `bits` bits, by double hashing.
fn probes((a, b): (u64, u64), bits: u64) -> impl Iterator<Item = u64> {
    (0..BLOOM_PROBES).map(move |i| a.wrapping_add(i.wrapping_mul(b)) % bits)
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn put_section(out: &mut Vec<u8>, section: &Section) {
    put_bytes(out, section.first_key.as_bytes());
    out.extend_from_slice(&section.offset.to_le_bytes());
    out.extend_from_slice(&section.bytes.to_le_bytes());
    out.extend_from_slice(&section.first_sequence.to_le_bytes());
    out.extend_from_slice(&section.frames.to_le_bytes());
}

/// A cursor over decoded bytes that fails closed on any short or malformed field.
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], StorageError> {
        if self.0.len() < n {
            return Err(corruption("truncated run field"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn u32(&mut self) -> Result<u32, StorageError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, StorageError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<&'a [u8], StorageError> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn text(&mut self) -> Result<String, StorageError> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| corruption("run key is not text"))
    }
    fn section(&mut self) -> Result<Section, StorageError> {
        Ok(Section {
            first_key: self.text()?,
            offset: self.u64()?,
            bytes: self.u64()?,
            first_sequence: self.u64()?,
            frames: self.u32()?,
        })
    }
    /// `count` sections, in strictly increasing key order, each ending before `limit`.
    fn sections(&mut self, count: usize, limit: u64) -> Result<Vec<Section>, StorageError> {
        let mut sections: Vec<Section> = Vec::with_capacity(count.min(1 << 20));
        for _ in 0..count {
            let section = self.section()?;
            if section.offset.saturating_add(section.bytes) > limit
                || sections
                    .last()
                    .is_some_and(|prior| prior.first_key >= section.first_key)
            {
                return Err(corruption("run index out of order"));
            }
            sections.push(section);
        }
        Ok(sections)
    }
    /// A filter and its bit count, checked against its length.
    fn filter(&mut self) -> Result<(Vec<u8>, u64), StorageError> {
        let bloom = self.bytes()?.to_vec();
        let bits = self.u64()?;
        if bloom.is_empty() || bits == 0 || bits > bloom.len() as u64 * 8 {
            return Err(corruption("malformed run filter"));
        }
        Ok((bloom, bits))
    }
}

/// Writes `plaintext` as one or more frames, returning how many.
fn write_frames(
    file: &mut FileBox,
    id: FileId,
    key: &[u8; 32],
    sequence: &mut u64,
    kind: u8,
    plaintext: &[u8],
) -> Result<u32, StorageError> {
    let mut frames = 0;
    for chunk in plaintext
        .chunks(CHUNK_BYTES)
        .chain(plaintext.is_empty().then_some(&[][..]))
    {
        write_frame(file, RUN3_MAGIC, id, key, sequence, kind, chunk)?;
        frames += 1;
    }
    Ok(frames)
}

/// A run being written: where the next section goes.
struct Writer<'a> {
    file: FileBox,
    id: FileId,
    key: &'a [u8; 32],
    sequence: u64,
    offset: u64,
}

impl Writer<'_> {
    fn section(
        &mut self,
        kind: u8,
        first_key: String,
        plaintext: &[u8],
    ) -> Result<Section, StorageError> {
        let first_sequence = self.sequence;
        let before = self.file.stream_position().map_err(unavailable)?;
        let frames = write_frames(
            &mut self.file,
            self.id,
            self.key,
            &mut self.sequence,
            kind,
            plaintext,
        )?;
        let bytes = self.file.stream_position().map_err(unavailable)? - before;
        let section = Section {
            first_key,
            offset: self.offset,
            bytes,
            first_sequence,
            frames,
        };
        self.offset += bytes;
        Ok(section)
    }
}

/// The blocks of the partition being filled and the hashes of the keys and groups in them.
#[derive(Default)]
struct Pending {
    blocks: Vec<Section>,
    hashes: Vec<(u64, u64)>,
    /// The last key filed here, so a group is filed once per partition.
    last: Option<String>,
}

impl Pending {
    fn file(&mut self, key: &str) {
        self.hashes.push(hashes(key.as_bytes()));
        if let Some(cut) = key.find('\0') {
            let fresh = self
                .last
                .as_ref()
                .is_none_or(|last| last.as_bytes().get(..=cut) != key.as_bytes().get(..=cut));
            if fresh {
                self.hashes.push(hashes(&key.as_bytes()[..cut]));
            }
        }
        self.last = Some(key.to_owned());
    }
    /// The partition's plaintext: its blocks, then a filter sized to what it files.
    fn encode(&mut self) -> Result<Vec<u8>, StorageError> {
        let bits = (self.hashes.len().max(1) as u64).saturating_mul(BLOOM_BITS_PER_KEY as u64);
        let mut bloom = vec![
            0u8;
            usize::try_from(bits.div_ceil(8))
                .map_err(|_| unavailable_message("run filter too large"))?
        ];
        for &hashed in &self.hashes {
            for bit in probes(hashed, bits) {
                bloom[(bit / 8) as usize] |= 1 << (bit % 8);
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(&(self.blocks.len() as u32).to_le_bytes());
        for block in &self.blocks {
            put_section(&mut out, block);
        }
        put_bytes(&mut out, &bloom);
        out.extend_from_slice(&bits.to_le_bytes());
        *self = Self::default();
        Ok(out)
    }
}

/// Writes `entries`, which must be in strictly increasing key order, as a new run under
/// `directory`, synced but not yet listed anywhere. Returns the run's file identity. Holds
/// one block and one partition's index and key hashes at a time, whatever the run's size.
pub(crate) fn write_run(
    fs: &dyn FileSystem,
    directory: &Path,
    key: &[u8; 32],
    entries: impl IntoIterator<Item = Result<Entry, StorageError>>,
) -> Result<FileId, StorageError> {
    let (id, file) = create_data_file(fs, directory, "run", RUN3_MAGIC)?;
    let mut w = Writer {
        file,
        id,
        key,
        sequence: 0,
        offset: FILE_HEADER as u64,
    };
    let mut count = 0u64;
    let mut block = Vec::with_capacity(BLOCK_BYTES + 1024);
    let mut first_key: Option<String> = None;
    let mut last: Option<String> = None;
    let mut pending = Pending::default();
    let mut partitions = Vec::new();
    let flush_block = |w: &mut Writer<'_>,
                       block: &mut Vec<u8>,
                       first_key: &mut Option<String>,
                       pending: &mut Pending,
                       partitions: &mut Vec<Section>,
                       last_block: bool|
     -> Result<(), StorageError> {
        if let Some(first) = first_key.take() {
            let section = w.section(BLOCK, first, block)?;
            pending.blocks.push(section);
            block.clear();
        }
        if !pending.blocks.is_empty() && (last_block || pending.blocks.len() >= PARTITION_BLOCKS) {
            let first = pending.blocks[0].first_key.clone();
            let plaintext = pending.encode()?;
            partitions.push(w.section(PARTITION, first, &plaintext)?);
        }
        Ok(())
    };
    for entry in entries {
        // A failed read of the source aborts the run; the file stays unlisted and is removed.
        let (entry_key, value) = entry?;
        if last.as_ref().is_some_and(|last| *last >= entry_key) {
            return Err(unavailable_message("run entries out of order"));
        }
        if first_key.is_none() {
            first_key = Some(entry_key.clone());
        }
        put_bytes(&mut block, entry_key.as_bytes());
        match &value {
            Some(bytes) => {
                block.push(1);
                put_bytes(&mut block, bytes);
            }
            None => block.push(0),
        }
        pending.file(&entry_key);
        count += 1;
        last = Some(entry_key);
        if block.len() >= BLOCK_BYTES {
            flush_block(
                &mut w,
                &mut block,
                &mut first_key,
                &mut pending,
                &mut partitions,
                false,
            )?;
        }
    }
    flush_block(
        &mut w,
        &mut block,
        &mut first_key,
        &mut pending,
        &mut partitions,
        true,
    )?;
    let mut index = Vec::new();
    index.extend_from_slice(&count.to_le_bytes());
    index.extend_from_slice(&(partitions.len() as u32).to_le_bytes());
    for partition in &partitions {
        put_section(&mut index, partition);
    }
    let index_offset = w.offset;
    let index_sequence = w.sequence;
    let index_frames = write_frames(&mut w.file, id, key, &mut w.sequence, INDEX, &index)?;
    let mut footer = Vec::with_capacity(FOOTER_BYTES);
    footer.extend_from_slice(&index_offset.to_le_bytes());
    footer.extend_from_slice(&index_sequence.to_le_bytes());
    footer.extend_from_slice(&index_frames.to_le_bytes());
    footer.extend_from_slice(&(index.len() as u64).to_le_bytes());
    // The footer has a fixed size and a reserved sequence, so it is found from the file end.
    let bytes = encode_frame(RUN3_MAGIC, id, key, FOOTER_SEQUENCE, FOOTER, &footer)?;
    w.file.write_all(&bytes).map_err(unavailable)?;
    w.file.sync_all().map_err(unavailable)?;
    sync_directory(fs, directory)?;
    Ok(id)
}

/// Authenticates and decrypts one frame at the start of `bytes`, which must carry `kind` and
/// sequence `sequence`. Returns its plaintext and the bytes it took.
fn decode_frame(
    bytes: &[u8],
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    sequence: u64,
    kind: u8,
) -> Result<(Vec<u8>, usize), StorageError> {
    let header: [u8; FRAME_HEADER] = bytes
        .get(..FRAME_HEADER)
        .and_then(|h| h.try_into().ok())
        .ok_or_else(|| corruption("run frame cut short"))?;
    if Sha256::digest(&header[..17])[..4] != header[17..] {
        return Err(corruption("run frame header checksum mismatch"));
    }
    let cipher_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    let found = u64::from_le_bytes(header[4..12].try_into().unwrap());
    let plain_len = u32::from_le_bytes(header[13..17].try_into().unwrap()) as usize;
    if found != sequence
        || header[12] != kind
        || plain_len > CHUNK_BYTES
        || cipher_len != plain_len + TAG_BYTES
    {
        return Err(corruption("invalid run frame"));
    }
    let ciphertext = bytes
        .get(FRAME_HEADER..FRAME_HEADER + cipher_len)
        .ok_or_else(|| corruption("run frame cut short"))?;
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
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| corruption("run frame authentication failed"))?;
    Ok((plaintext, FRAME_HEADER + cipher_len))
}

/// Reads the frames of `section` and returns their joined plaintext.
fn read_frames(
    file: &mut FileBox,
    magic: &[u8; 8],
    id: FileId,
    key: &[u8; 32],
    section: &Section,
    kind: u8,
) -> Result<Vec<u8>, StorageError> {
    file.seek(SeekFrom::Start(section.offset))
        .map_err(unavailable)?;
    let mut out = Vec::new();
    for n in 0..u64::from(section.frames) {
        match read_frame(file, magic, id, key, section.first_sequence + n)? {
            FrameRead::Frame(found, bytes) if found == kind => out.extend_from_slice(&bytes),
            _ => return Err(corruption("missing or mistyped run frame")),
        }
    }
    Ok(out)
}

pub(crate) fn run_file(directory: &Path, id: FileId) -> PathBuf {
    directory.join(file_name(id, "run"))
}

impl Run {
    /// Opens a run: authenticates its footer and top-level index and loads that index (for
    /// a run written before partitions, the whole index and filter).
    pub(crate) fn open(
        fs: Arc<dyn FileSystem>,
        directory: &Path,
        id: FileId,
        key: [u8; 32],
    ) -> Result<Self, StorageError> {
        let path = run_file(directory, id);
        let (magic, mut file) = match open_data_file(&*fs, &path, RUN3_MAGIC, id) {
            Ok(file) => (RUN3_MAGIC, file),
            Err(_) => (RUN2_MAGIC, open_data_file(&*fs, &path, RUN2_MAGIC, id)?),
        };
        let size = file.size().map_err(unavailable)?;
        let footer_frame = (FRAME_HEADER + FOOTER_BYTES + TAG_BYTES) as u64;
        if size < FILE_HEADER as u64 + footer_frame {
            return Err(corruption("run shorter than its footer"));
        }
        file.seek(SeekFrom::Start(size - footer_frame))
            .map_err(unavailable)?;
        let footer = match read_frame(&mut file, magic, id, &key, FOOTER_SEQUENCE)? {
            FrameRead::Frame(FOOTER, bytes) if bytes.len() == FOOTER_BYTES => bytes,
            _ => return Err(corruption("invalid run footer")),
        };
        let mut f = Reader(&footer);
        let (index_offset, index_sequence, index_frames, index_len) =
            (f.u64()?, f.u64()?, f.u32()?, f.u64()?);
        if index_offset >= size || index_len > size {
            return Err(corruption("run index out of bounds"));
        }
        let section = Section {
            first_key: String::new(),
            offset: index_offset,
            bytes: index_len,
            first_sequence: index_sequence,
            frames: index_frames,
        };
        let index = read_frames(&mut file, magic, id, &key, &section, INDEX)?;
        if index.len() as u64 != index_len {
            return Err(corruption("run index length mismatch"));
        }
        let mut r = Reader(&index);
        let entries = r.u64()?;
        let count = r.u32()? as usize;
        let sections = r.sections(count, index_offset)?;
        let (partitions, pinned) = if magic == RUN3_MAGIC {
            (sections, None)
        } else {
            // The whole index and filter; runs written before the filter's bit count was
            // recorded used `entries * 10`.
            let bloom = r.bytes()?.to_vec();
            let bloom_bits = if r.0.is_empty() {
                (bloom.len() as u64 * 8).min(entries.max(1) * BLOOM_BITS_PER_KEY as u64)
            } else {
                r.u64()?
            };
            if bloom.is_empty() || bloom_bits == 0 || bloom_bits > bloom.len() as u64 * 8 {
                return Err(corruption("malformed run index"));
            }
            let whole = Section {
                first_key: sections
                    .first()
                    .map(|b| b.first_key.clone())
                    .unwrap_or_default(),
                offset: 0,
                bytes: 0,
                first_sequence: 0,
                frames: 0,
            };
            let part = Partition {
                blocks: sections,
                bloom,
                bloom_bits,
            };
            (vec![whole], Some(Arc::new(part)))
        };
        if !r.0.is_empty() {
            return Err(corruption("malformed run index"));
        }
        Ok(Self {
            file,
            id,
            key,
            magic,
            partitions,
            pinned,
            instance: NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            entries,
        })
    }

    pub(crate) fn entries(&self) -> u64 {
        self.entries
    }

    /// Bytes this run holds in memory whatever is read: the top-level index, or for a run
    /// written before partitions, its whole index and filter.
    #[cfg(test)]
    pub(crate) fn resident_bytes(&self) -> usize {
        self.pinned.as_ref().map_or(0, |part| part.size())
            + self
                .partitions
                .iter()
                .map(|p| p.first_key.len() + std::mem::size_of::<Section>())
                .sum::<usize>()
    }

    /// The decrypted plaintext of a section.
    fn read_section(&self, section: &Section, kind: u8) -> Result<Vec<u8>, StorageError> {
        let length =
            usize::try_from(section.bytes).map_err(|_| corruption("run section too large"))?;
        let mut raw = vec![0; length];
        if self
            .file
            .read_at(&mut raw, section.offset)
            .map_err(unavailable)?
            != length
        {
            return Err(corruption("run section cut short"));
        }
        let mut bytes = Vec::new();
        let mut at = 0;
        for n in 0..u64::from(section.frames) {
            let (plaintext, used) = decode_frame(
                &raw[at..],
                self.magic,
                self.id,
                &self.key,
                section.first_sequence + n,
                kind,
            )?;
            bytes.extend_from_slice(&plaintext);
            at += used;
        }
        if at != length {
            return Err(corruption("run section length mismatch"));
        }
        Ok(bytes)
    }

    /// Partition `index`, from the shared cache or read and decoded into it.
    fn partition(&self, index: usize) -> Result<Arc<Partition>, StorageError> {
        if let Some(part) = &self.pinned {
            return Ok(part.clone());
        }
        let at = (self.instance, index as u64);
        if let Some(part) = PARTITIONS
            .lock()
            .map_err(|_| unavailable_message("partition cache"))?
            .get(at)
        {
            return Ok(part);
        }
        let section = &self.partitions[index];
        let bytes = self.read_section(section, PARTITION)?;
        let mut r = Reader(&bytes);
        let count = r.u32()? as usize;
        let blocks = r.sections(count, u64::MAX)?;
        let (bloom, bloom_bits) = r.filter()?;
        if !r.0.is_empty() || blocks.first().map(|b| &b.first_key) != Some(&section.first_key) {
            return Err(corruption("malformed run partition"));
        }
        let part = Arc::new(Partition {
            blocks,
            bloom,
            bloom_bits,
        });
        PARTITIONS
            .lock()
            .map_err(|_| unavailable_message("partition cache"))?
            .put(at, part.clone());
        Ok(part)
    }

    /// A block from the block cache, if held there.
    fn cached_block(&self, block: &Section) -> Result<Option<Arc<Block>>, StorageError> {
        Ok(BLOCKS
            .lock()
            .map_err(|_| unavailable_message("block cache"))?
            .get((self.instance, block.offset)))
    }

    /// A block for a point lookup: from the block cache, or decoded and kept there.
    fn kept_block(&self, block: &Section) -> Result<Arc<Block>, StorageError> {
        if let Some(held) = self.cached_block(block)? {
            return Ok(held);
        }
        let entries = Arc::new(self.block(block)?);
        BLOCKS
            .lock()
            .map_err(|_| unavailable_message("block cache"))?
            .put((self.instance, block.offset), entries.clone());
        Ok(entries)
    }

    /// Reads and decodes a block.
    fn block(&self, block: &Section) -> Result<Block, StorageError> {
        let bytes = self.read_section(block, BLOCK)?;
        let mut r = Reader(&bytes);
        let mut entries = Vec::new();
        while !r.0.is_empty() {
            let key = r.text()?;
            let value = match r.take(1)?[0] {
                0 => None,
                1 => Some(r.bytes()?.to_vec()),
                _ => return Err(corruption("unknown run entry kind")),
            };
            if entries
                .last()
                .is_some_and(|(prior, _): &Entry| *prior >= key)
            {
                return Err(corruption("run block out of order"));
            }
            entries.push((key, value));
        }
        if entries.first().map(|(k, _)| k) != Some(&block.first_key) {
            return Err(corruption("run block does not start at its indexed key"));
        }
        Ok(entries)
    }

    /// The partition that would hold `key`: the last whose first key is not greater.
    fn partition_for(&self, key: &str) -> Option<usize> {
        let after = self
            .partitions
            .partition_point(|p| p.first_key.as_str() <= key);
        after.checked_sub(1)
    }

    /// False when the run holds neither `key` nor, for a group, any key in it. Reads the
    /// partitions that could hold it.
    pub(crate) fn may_hold(&self, key: &str) -> Result<bool, StorageError> {
        // A group's keys follow it with a NUL, so they lie from `key` to `key\x01`.
        let first = self.partition_for(key).unwrap_or(0);
        let Some(last) = self.partition_for(&format!("{key}\u{1}")) else {
            return Ok(false);
        };
        for index in first..=last {
            if self.partition(index)?.may_hold(key) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `Some(Some(value))` for a value, `Some(None)` for a tombstone, `None` if the run does
    /// not hold the key.
    pub(crate) fn get(&self, key: &str) -> Result<Option<Option<Vec<u8>>>, StorageError> {
        let Some(index) = self.partition_for(key) else {
            return Ok(None);
        };
        let part = self.partition(index)?;
        if !part.may_hold(key) {
            return Ok(None);
        }
        let Some(block) = part.block_for(key) else {
            return Ok(None);
        };
        let entries = self.kept_block(&part.blocks[block])?;
        Ok(entries
            .binary_search_by(|(k, _)| k.as_str().cmp(key))
            .ok()
            .map(|at| entries[at].1.clone()))
    }

    /// Entries with `start <= key < end`, in key order, read block by block.
    #[cfg(test)]
    pub(crate) fn range(
        &self,
        start: &str,
        end: &str,
    ) -> impl Iterator<Item = Result<Entry, StorageError>> + '_ {
        self.range_bounds(
            std::ops::Bound::Included(start.to_owned()),
            std::ops::Bound::Excluded(end.to_owned()),
        )
    }

    /// Entries within the bounds, in key order, read block by block (and partition by
    /// partition) only as consumed. Stops at the first failed read, after yielding it.
    pub(crate) fn range_bounds(
        &self,
        low: std::ops::Bound<String>,
        high: std::ops::Bound<String>,
    ) -> impl Iterator<Item = Result<Entry, StorageError>> + '_ {
        self.range_filling(low, high, 0)
    }

    /// `range_bounds` for the keys of one group (an index entry and the records holding it),
    /// which queries read again and again: its first `PARTITION_BLOCKS` blocks, about 1 MiB,
    /// stay in the block cache as a point lookup's do. A larger group fills no more, so one
    /// read of it does not push out the blocks lookups keep using.
    pub(crate) fn group_range(
        &self,
        low: std::ops::Bound<String>,
        high: std::ops::Bound<String>,
    ) -> impl Iterator<Item = Result<Entry, StorageError>> + '_ {
        self.range_filling(low, high, PARTITION_BLOCKS)
    }

    /// Entries within the bounds; the first `fill` blocks read from the file are kept in the
    /// block cache.
    fn range_filling(
        &self,
        low: std::ops::Bound<String>,
        high: std::ops::Bound<String>,
        mut fill: usize,
    ) -> impl Iterator<Item = Result<Entry, StorageError>> + '_ {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let below_high = move |key: &str, high: &std::ops::Bound<String>| match high {
            Included(h) => key <= h.as_str(),
            Excluded(h) => key < h.as_str(),
            Unbounded => true,
        };
        let above_low = move |key: &str, low: &std::ops::Bound<String>| match low {
            Included(l) => key >= l.as_str(),
            Excluded(l) => key > l.as_str(),
            Unbounded => true,
        };
        let start = match &low {
            Included(k) | Excluded(k) => Some(k.clone()),
            Unbounded => None,
        };
        let mut part_at = start
            .as_deref()
            .and_then(|k| self.partition_for(k))
            .unwrap_or(0);
        let mut current: Option<(Arc<Partition>, usize)> = None;
        let mut first_block = true;
        // The block being read and the position in it: a cached block is shared, not copied,
        // and only the entries returned are cloned.
        let mut buffer: (Arc<Block>, usize) = (Arc::new(Vec::new()), 0);
        let mut done = false;
        std::iter::from_fn(move || {
            loop {
                if done {
                    return None;
                }
                while let Some((key, value)) = buffer.0.get(buffer.1) {
                    buffer.1 += 1;
                    if !above_low(key, &low) {
                        continue;
                    }
                    if !below_high(key, &high) {
                        done = true;
                        return None;
                    }
                    return Some(Ok((key.clone(), value.clone())));
                }
                if current.is_none() {
                    let section = self.partitions.get(part_at)?;
                    if !first_block && !below_high(&section.first_key, &high) {
                        return None;
                    }
                    match self.partition(part_at) {
                        Ok(part) => {
                            let at = if first_block {
                                start
                                    .as_deref()
                                    .and_then(|k| part.block_for(k))
                                    .unwrap_or(0)
                            } else {
                                0
                            };
                            current = Some((part, at));
                        }
                        Err(error) => {
                            done = true;
                            return Some(Err(error));
                        }
                    }
                }
                let (part, at) = current.as_mut()?;
                let Some(block) = part.blocks.get(*at) else {
                    current = None;
                    part_at += 1;
                    continue;
                };
                if !first_block && !below_high(&block.first_key, &high) {
                    return None;
                }
                first_block = false;
                *at += 1;
                // Scans and merges read the cache but never fill it, so one pass over a
                // run does not push out the blocks lookups keep using; a group read fills
                // its first blocks (`group_range`).
                let read = match self.cached_block(block) {
                    Ok(Some(held)) => Ok(held),
                    Ok(None) if fill > 0 => {
                        fill -= 1;
                        self.kept_block(block)
                    }
                    Ok(None) => self.block(block).map(Arc::new),
                    Err(error) => Err(error),
                };
                match read {
                    Ok(entries) => buffer = (entries, 0),
                    Err(error) => {
                        done = true;
                        return Some(Err(error));
                    }
                }
            }
        })
    }
}

/// Sources of entries in key order, newest first.
pub(crate) type Sources<'a> = Vec<Box<dyn Iterator<Item = Result<Entry, StorageError>> + 'a>>;

/// Merges sorted `sources`, newest first, into one sorted stream: at equal keys the newest
/// source's entry wins and the rest are skipped. Tombstones are kept unless `drop_tombstones`,
/// which is right only when the merge covers every older run (nothing older left to hide).
/// ponytail: linear scan for the least key; sources stay few (`MAX_RUNS` plus one).
pub(crate) fn merge(
    sources: Sources<'_>,
    drop_tombstones: bool,
) -> impl Iterator<Item = Result<Entry, StorageError>> + '_ {
    let mut sources: Vec<_> = sources.into_iter().map(Iterator::peekable).collect();
    std::iter::from_fn(move || {
        loop {
            if let Some(failed) = sources
                .iter_mut()
                .position(|source| matches!(source.peek(), Some(Err(_))))
            {
                return sources[failed].next();
            }
            let mut least: Option<(usize, &String)> = None;
            for (i, source) in sources.iter_mut().enumerate() {
                if let Some(Ok((key, _))) = source.peek() {
                    // Strictly less only: at a tie the earlier (newer) source stays.
                    if least.is_none_or(|(_, lk)| key < lk) {
                        least = Some((i, key));
                    }
                }
            }
            let chosen = least?.0;
            let Some(Ok(entry)) = sources[chosen].next() else {
                unreachable!("peeked an entry")
            };
            for source in sources.iter_mut().skip(chosen + 1) {
                if matches!(source.peek(), Some(Ok((key, _))) if *key == entry.0) {
                    source.next();
                }
            }
            if entry.1.is_none() && drop_tombstones {
                continue;
            }
            return Some(Ok(entry));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_takes_the_newest_entry_per_key_and_drops_tombstones_only_when_asked() {
        let e = |k: &str, v: Option<&str>| Ok((k.to_owned(), v.map(|v| v.as_bytes().to_vec())));
        let sources = |_: ()| -> Sources<'static> {
            vec![
                Box::new(vec![e("b", None), e("d", Some("new"))].into_iter()),
                Box::new(
                    vec![e("a", Some("1")), e("b", Some("old")), e("d", Some("old"))].into_iter(),
                ),
                Box::new(vec![e("b", Some("older")), e("c", Some("3"))].into_iter()),
            ]
        };
        let kept: Vec<Entry> = merge(sources(()), false).map(Result::unwrap).collect();
        let want = |v: Vec<(&str, Option<&str>)>| -> Vec<Entry> {
            v.into_iter()
                .map(|(k, v)| (k.to_owned(), v.map(|v| v.as_bytes().to_vec())))
                .collect()
        };
        assert_eq!(
            kept,
            want(vec![
                ("a", Some("1")),
                ("b", None),
                ("c", Some("3")),
                ("d", Some("new"))
            ])
        );
        let dropped: Vec<Entry> = merge(sources(()), true).map(Result::unwrap).collect();
        assert_eq!(
            dropped,
            want(vec![("a", Some("1")), ("c", Some("3")), ("d", Some("new"))])
        );
        // A failed read surfaces as an error, never as a skipped entry.
        let failing: Sources<'static> = vec![
            Box::new(vec![e("a", Some("1"))].into_iter()),
            Box::new(vec![Err(StorageError::Corruption("block".into()))].into_iter()),
        ];
        assert!(merge(failing, false).any(|entry| entry.is_err()));
    }

    fn disk() -> (SimFs, Arc<dyn FileSystem>, PathBuf) {
        let sim = SimFs::new();
        let fs: Arc<dyn FileSystem> = Arc::new(sim.clone());
        let dir = PathBuf::from("/db/runs");
        fs.create_dir_all(&dir).unwrap();
        (sim, fs, dir)
    }

    fn entries(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| {
                let value =
                    (i % 7 != 3).then(|| format!("value-{i}-{}", "x".repeat(i % 300)).into_bytes());
                (format!("k{i:08}"), value)
            })
            .collect()
    }

    #[test]
    fn a_run_reads_back_every_entry_by_key_and_by_range() {
        let (_, fs, dir) = disk();
        let written = entries(5_000);
        let id = write_run(&*fs, &dir, &[3; 32], written.clone().into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert!(
            run.partition(0).unwrap().blocks.len() > 10,
            "large enough for many blocks"
        );
        assert_eq!(run.entries(), 5_000);
        for (k, v) in written.iter().step_by(37) {
            assert_eq!(run.get(k).unwrap(), Some(v.clone()), "{k}");
        }
        assert_eq!(run.get("k99999999").unwrap(), None);
        assert_eq!(run.get("a").unwrap(), None);
        let middle: Vec<_> = run
            .range("k00001000", "k00002000")
            .map(Result::unwrap)
            .collect();
        assert_eq!(middle, written[1000..2000].to_vec());
        let all: Vec<_> = run.range("", "l").map(Result::unwrap).collect();
        assert_eq!(all, written);
    }

    #[test]
    fn a_value_larger_than_a_frame_spans_frames() {
        let (_, fs, dir) = disk();
        let big = vec![7u8; 3 * CHUNK_BYTES + 11];
        let written = vec![("a".to_owned(), Some(big.clone())), ("b".to_owned(), None)];
        let id = write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert_eq!(run.get("a").unwrap(), Some(Some(big)));
        assert_eq!(run.get("b").unwrap(), Some(None));
    }

    #[test]
    fn a_changed_byte_or_a_wrong_key_refuses_to_read() {
        let (sim, fs, dir) = disk();
        let id = write_run(&*fs, &dir, &[3; 32], entries(500).into_iter().map(Ok)).unwrap();
        assert!(Run::open(fs.clone(), &dir, id, [4; 32]).is_err());
        let path = run_file(&dir, id);
        let mut bytes = Vec::new();
        fs.open(&path).unwrap().read_to_end(&mut bytes).unwrap();
        for position in [FILE_HEADER + 40, bytes.len() / 2, bytes.len() - 10] {
            let copy = sim.crash(|_, _| false);
            let tampered: Arc<dyn FileSystem> = Arc::new(copy);
            let mut changed = bytes.clone();
            changed[position] ^= 1;
            tampered.remove_file(&path).unwrap();
            let mut file = tampered.create_new(&path).unwrap();
            file.write_all(&changed).unwrap();
            file.sync_all().unwrap();
            let result = Run::open(tampered.clone(), &dir, id, [3; 32]).and_then(|run| {
                run.range("", "l")
                    .collect::<Result<Vec<_>, _>>()
                    .map(|_| ())
            });
            assert!(result.is_err(), "byte {position} changed undetected");
        }
    }

    #[test]
    fn an_open_run_stays_readable_after_its_file_is_removed() {
        // A checkpoint replaces the run while older snapshots may still read it.
        for fs in [Arc::new(SimFs::new()) as Arc<dyn FileSystem>, real()] {
            let scratch = tempfile::tempdir().unwrap();
            let dir = scratch.path().join("runs");
            fs.create_dir_all(&dir).unwrap();
            let written = entries(2_000);
            let id = write_run(&*fs, &dir, &[3; 32], written.clone().into_iter().map(Ok)).unwrap();
            let run = Run::open(fs.clone(), &dir, id, [3; 32]).unwrap();
            fs.remove_file(&run_file(&dir, id)).unwrap();
            assert_eq!(
                run.get(&written[1234].0).unwrap(),
                Some(written[1234].1.clone())
            );
            assert_eq!(run.range("", "l").count(), 2_000);
        }
    }

    #[test]
    fn entries_out_of_order_are_refused() {
        let (_, fs, dir) = disk();
        let written = vec![("b".to_owned(), None), ("a".to_owned(), None)];
        assert!(write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok)).is_err());
    }

    #[test]
    fn the_filter_files_every_group_and_rules_out_most_absent_ones() {
        let (_, fs, dir) = disk();
        // 2,000 groups of one to three keys each, plus plain keys around them.
        let mut written: Vec<Entry> = (0..2_000)
            .flat_map(|g| (0..=g % 3).map(move |r| (format!("e{g:05}\0r{r}"), Some(vec![]))))
            .collect();
        written.push(("plain".to_owned(), Some(vec![1])));
        let id = write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        for g in 0..2_000 {
            assert!(
                run.may_hold(&format!("e{g:05}")).unwrap(),
                "group {g} filed"
            );
        }
        let false_positives = (2_000..12_000)
            .filter(|g| run.may_hold(&format!("e{g:05}")).unwrap())
            .count();
        assert!(false_positives < 300, "{false_positives} of 10,000");
    }

    #[test]
    fn partitions_keep_lookups_exact_while_memory_stays_bounded() {
        let (_, fs, dir) = disk();
        // 200 groups of 30 keys with 2 KiB values: about 12 MiB, so about a dozen
        // partitions, and groups that cross partition boundaries.
        let value = vec![7u8; 2048];
        let written: Vec<Entry> = (0..200)
            .flat_map(|g| (0..30).map(move |r| format!("e{g:04}\0r{r:02}")))
            .map(|k| (k, Some(value.clone())))
            .collect();
        let id = write_run(&*fs, &dir, &[3; 32], written.clone().into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert!(run.partitions.len() >= 10, "{}", run.partitions.len());
        assert!(run.pinned.is_none());
        let crossing = (1..run.partitions.len())
            .filter(|&p| {
                let first = &run.partitions[p].first_key;
                let last_before = run
                    .partition(p - 1)
                    .unwrap()
                    .blocks
                    .last()
                    .unwrap()
                    .first_key
                    .clone();
                first.split('\0').next() == last_before.split('\0').next()
            })
            .count();
        assert!(crossing > 0, "some group crosses a partition boundary");
        // What an open run holds whatever is read: one first key per partition.
        assert!(run.resident_bytes() < 2048, "{}", run.resident_bytes());
        for g in 0..200 {
            let group = format!("e{g:04}");
            assert!(run.may_hold(&group).unwrap(), "{group}");
            let held: Vec<_> = run
                .range(&format!("{group}\0"), &format!("{group}\u{1}"))
                .map(Result::unwrap)
                .collect();
            assert_eq!(held.len(), 30, "{group}");
        }
        for (key, value) in written.iter().step_by(97) {
            assert_eq!(run.get(key).unwrap(), Some(value.clone()));
        }
        let all: Vec<_> = run.range("", "f").map(Result::unwrap).collect();
        assert_eq!(all, written);
        // A range that starts mid-run and ends mid-run.
        let middle: Vec<_> = run
            .range(&written[1234].0, &written[4321].0)
            .map(Result::unwrap)
            .collect();
        assert_eq!(middle, written[1234..4321].to_vec());
        let cache = PARTITIONS.lock().unwrap();
        assert!(
            cache.bytes
                <= cache.budget.max(
                    cache
                        .held
                        .values()
                        .map(|(p, _)| p.size())
                        .max()
                        .unwrap_or(0)
                )
        );
    }

    #[test]
    fn the_partition_cache_drops_the_least_recently_used_beyond_its_budget() {
        let part = |n: usize| {
            Arc::new(Partition {
                blocks: Vec::new(),
                bloom: vec![0; n],
                bloom_bits: 8,
            })
        };
        let mut cache = Cache::new(PARTITION_CACHE_BYTES);
        let quarter = PARTITION_CACHE_BYTES / 4;
        for i in 0..4 {
            cache.put((i, 0), part(quarter));
        }
        assert!(cache.get((0, 0)).is_some(), "used again, so newest");
        cache.put((9, 0), part(quarter));
        assert!(cache.bytes <= PARTITION_CACHE_BYTES);
        assert!(cache.get((0, 0)).is_some());
        assert!(cache.get((1, 0)).is_none(), "the least recently used went");
        assert_eq!(
            cache.bytes,
            cache.held.values().map(|(p, _)| p.size()).sum::<usize>()
        );
        assert_eq!(cache.by_use.len(), cache.held.len());
        cache.forget(9);
        assert!(cache.get((9, 0)).is_none());
        assert_eq!(cache.by_use.len(), cache.held.len());
        assert_eq!(
            cache.bytes,
            cache.held.values().map(|(p, _)| p.size()).sum::<usize>()
        );
    }

    #[test]
    fn oversized_parts_do_not_exceed_the_cache_budget_or_evict_hot_parts() {
        let part = |bytes| {
            Arc::new(Partition {
                blocks: Vec::new(),
                bloom: vec![0; bytes],
                bloom_bits: 8,
            })
        };
        let small = part(8);
        let mut cache = Cache::new(small.charge());
        cache.put((1, 0), small.clone());
        cache.put((2, 0), part(4096));
        assert!(cache.get((1, 0)).is_some());
        assert!(cache.get((2, 0)).is_none());
        assert!(cache.bytes <= cache.budget);
        cache.budget = 0;
        cache.trim();
        cache.put((3, 0), small);
        assert_eq!(cache.bytes, 0);
        assert!(cache.held.is_empty());
        assert!(cache.by_use.is_empty());
    }

    #[test]
    fn a_run_written_before_partitions_still_reads() {
        // Written by the previous format's writer: 400 entries like `entries(400)`, key
        // [3; 32].
        let (_, fs, dir) = disk();
        let name = "d0100e2b67b15330d4db0be01ee25748";
        let bytes = include_bytes!("../../tests/fixtures/d0100e2b67b15330d4db0be01ee25748.run");
        let mut file = fs.create_new(&dir.join(format!("{name}.run"))).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        let mut id = [0u8; 16];
        for (i, byte) in id.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&name[i * 2..i * 2 + 2], 16).unwrap();
        }
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert!(run.pinned.is_some());
        let written = entries(400);
        for (key, value) in &written {
            assert_eq!(run.get(key).unwrap(), Some(value.clone()));
        }
        assert_eq!(
            run.range("", "l").map(Result::unwrap).collect::<Vec<_>>(),
            written
        );
        assert!(run.may_hold(&written[5].0).unwrap());
    }

    #[test]
    fn a_group_that_starts_a_partition_is_found() {
        let (_, fs, dir) = disk();
        // One entry per block, so every 64th group's only key starts a partition and the
        // partition before it does not hold the group.
        let written: Vec<Entry> = (0..200)
            .map(|g| (format!("g{g:04}\0r"), Some(vec![1; BLOCK_BYTES])))
            .collect();
        let id = write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert_eq!(
            run.partitions[1].first_key,
            format!("g{:04}\0r", PARTITION_BLOCKS)
        );
        for g in 0..200 {
            assert!(run.may_hold(&format!("g{g:04}")).unwrap(), "group {g}");
        }
    }

    /// Blocks of the open run `instance` held in the block cache.
    fn cached_blocks(instance: u64) -> usize {
        BLOCKS
            .lock()
            .unwrap()
            .held
            .keys()
            .filter(|(run, _)| *run == instance)
            .count()
    }

    #[test]
    fn point_lookups_keep_blocks_and_scans_only_read_them() {
        let (_, fs, dir) = disk();
        let value = vec![5u8; 512];
        let written: Vec<Entry> = (0..2_000)
            .map(|i| (format!("k{i:05}"), (i % 7 != 0).then(|| value.clone())))
            .collect();
        let id = write_run(&*fs, &dir, &[3; 32], written.clone().into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        let all = |run: &Run| run.range("", "l").map(Result::unwrap).collect::<Vec<_>>();
        // A full pass, as a merge makes, leaves no block behind.
        assert_eq!(all(&run), written);
        assert_eq!(cached_blocks(run.instance), 0);
        for (key, value) in &written {
            assert_eq!(run.get(key).unwrap(), Some(value.clone()), "{key}");
            assert_eq!(run.get(&format!("{key}x")).unwrap(), None);
        }
        let kept = cached_blocks(run.instance);
        assert!(kept > 1, "lookups keep their blocks");
        // Served from the cache, lookups and passes return the same entries.
        for (key, value) in &written {
            assert_eq!(run.get(key).unwrap(), Some(value.clone()), "{key}");
        }
        assert_eq!(all(&run), written);
        assert_eq!(cached_blocks(run.instance), kept);
        let instance = run.instance;
        drop(run);
        assert_eq!(cached_blocks(instance), 0, "a closed run's blocks leave");
    }

    #[test]
    fn group_reads_keep_only_their_first_blocks_and_equal_plain_reads() {
        use std::ops::Bound::{Excluded, Included};
        let (_, fs, dir) = disk();
        let value = vec![9u8; 512];
        // A small group, then one spanning more than `PARTITION_BLOCKS` blocks.
        let mut written: Vec<Entry> = (0..40)
            .map(|i| (format!("a\0r{i:05}"), Some(value.clone())))
            .collect();
        written.extend(
            (0..PARTITION_BLOCKS * 40).map(|i| (format!("b\0r{i:06}"), Some(value.clone()))),
        );
        let id = write_run(&*fs, &dir, &[3; 32], written.clone().into_iter().map(Ok)).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        let bounds = |g: &str| (Included(format!("{g}\0")), Excluded(format!("{g}\u{1}")));
        let group = |run: &Run, g: &str| {
            let (low, high) = bounds(g);
            run.group_range(low, high)
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let plain = |run: &Run, g: &str| {
            let (low, high) = bounds(g);
            run.range_bounds(low, high)
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        let (small, large) = written.split_at(40);
        assert_eq!(plain(&run, "a"), small);
        assert_eq!(cached_blocks(run.instance), 0, "a plain read fills nothing");
        assert_eq!(group(&run, "a"), small);
        let kept = cached_blocks(run.instance);
        assert!(
            (1..=2).contains(&kept),
            "the small group's blocks stay: {kept}"
        );
        // Served from the cache, the same entries; nothing more is kept.
        assert_eq!(group(&run, "a"), small);
        assert_eq!(plain(&run, "a"), small);
        assert_eq!(cached_blocks(run.instance), kept);
        // A large group keeps at most its first `PARTITION_BLOCKS` blocks.
        assert_eq!(group(&run, "b"), large);
        let more = cached_blocks(run.instance) - kept;
        assert!((1..=PARTITION_BLOCKS).contains(&more), "{more}");
        assert_eq!(group(&run, "b"), large);
        assert_eq!(plain(&run, "b"), large);
    }

    #[test]
    fn a_copy_with_the_same_file_id_never_reads_another_runs_cached_parts() {
        // A database and a copy of it (a backup, or a planted file) can be open at once with
        // the same file id; a partition cached for one must not stand in for the other's.
        let (sim, fs, dir) = disk();
        let value = vec![7u8; 2048];
        let written: Vec<Entry> = (0..3_000)
            .map(|i| (format!("k{i:06}"), Some(value.clone())))
            .collect();
        let id = write_run(&*fs, &dir, &[3; 32], written.clone().into_iter().map(Ok)).unwrap();
        let original = Run::open(fs.clone(), &dir, id, [3; 32]).unwrap();
        assert!(original.partitions.len() > 2);
        for (key, value) in written.iter().step_by(50) {
            assert_eq!(original.get(key).unwrap(), Some(value.clone()));
        }
        // The copy differs in one byte inside its second partition.
        let target = &original.partitions[1];
        let mut bytes = Vec::new();
        fs.open(&run_file(&dir, id))
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes[(target.offset + target.bytes / 2) as usize] ^= 1;
        // And in a block of its first partition, which the original holds in the block cache.
        let block = original.partition(0).unwrap().blocks[0].clone();
        assert!(cached_blocks(original.instance) > 0);
        bytes[(block.offset + block.bytes / 2) as usize] ^= 1;
        let copy_fs: Arc<dyn FileSystem> = Arc::new(sim.crash(|_, _| false));
        let other = PathBuf::from("/db/copy");
        copy_fs.create_dir_all(&other).unwrap();
        let mut file = copy_fs.create_new(&run_file(&other, id)).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
        let copy = Run::open(copy_fs, &other, id, [3; 32]).unwrap();
        assert!(
            copy.get(&target.first_key).is_err(),
            "the copy reads its own, tampered partition"
        );
        assert!(
            copy.get(&written[0].0).is_err(),
            "the copy reads its own, tampered block"
        );
        assert_eq!(
            original.get(&target.first_key).unwrap(),
            Some(Some(value.clone()))
        );
        // A closed run's partitions leave the cache.
        let instance = original.instance;
        drop(original);
        assert_eq!(cached_blocks(instance), 0);
        assert!(
            !PARTITIONS
                .lock()
                .unwrap()
                .held
                .keys()
                .any(|(run, _)| *run == instance)
        );
    }
}
