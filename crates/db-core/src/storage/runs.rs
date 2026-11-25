//! Sorted runs: immutable files of records in key order, for data that does not fit in memory.
//!
//! A run is written once and never changed. Its layout, every part encrypted and authenticated
//! with the store's frame format (nonce = file id and frame sequence):
//!
//! ```text
//! header | block frames ... | index frames ... | footer frame (sequence u64::MAX)
//! ```
//!
//! A block holds about `BLOCK_BYTES` of entries in key order; one larger than a frame spans
//! several frames. The index names each block's first key, file offset, first frame sequence
//! and frame count. A bloom filter over every key lets a point lookup skip runs that cannot
//! hold the key, so a lookup reads at most one block per run. A key with a NUL byte also
//! files its part before the NUL, its group, so a lookup of a whole group (an index entry
//! and every record holding it) skips runs too. An entry is a value or a tombstone; a newer
//! run's tombstone hides an older run's value.
//!
//! ponytail: no block cache yet; every read decrypts its block. Add a bounded cache of
//! decrypted blocks when reads of cold data show up in measurements.

use super::*;

const RUN2_MAGIC: &[u8; 8] = b"UDBSST02";
/// Target plaintext bytes per block.
const BLOCK_BYTES: usize = 16 * 1024;
/// Bloom filter bits per key and probes; about 1 % false positives.
const BLOOM_BITS_PER_KEY: usize = 10;
const BLOOM_PROBES: u64 = 7;
const FOOTER_SEQUENCE: u64 = u64::MAX;
const FOOTER_BYTES: usize = 8 + 8 + 4 + 8;
/// Frame kinds inside a run.
const BLOCK: u8 = 5;
const INDEX: u8 = 6;
const FOOTER: u8 = 7;

/// One entry: `None` is a tombstone.
pub(crate) type Entry = (String, Option<Vec<u8>>);

#[derive(Debug, Clone)]
struct BlockRef {
    first_key: String,
    offset: u64,
    bytes: u64,
    first_sequence: u64,
    frames: u32,
}

/// An open run: its index and filter in memory, its blocks on disk.
pub(crate) struct Run {
    /// Held open for the run's life: a run replaced by a checkpoint stays readable to the
    /// snapshots that still name it. Blocks are read by position, so readers never share a
    /// cursor.
    file: FileBox,
    id: FileId,
    key: [u8; 32],
    blocks: Vec<BlockRef>,
    bloom: Vec<u8>,
    /// Bits of `bloom` in use.
    bloom_bits: u64,
    entries: u64,
}

fn fnv(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Bit positions for `key` in a filter of `bits` bits, by double hashing.
fn probes(key: &[u8], bits: u64) -> impl Iterator<Item = u64> {
    let (a, b) = (fnv(key, 0), fnv(key, 0x9e37_79b9_7f4a_7c15) | 1);
    (0..BLOOM_PROBES).map(move |i| a.wrapping_add(i.wrapping_mul(b)) % bits)
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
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
        write_frame(file, RUN2_MAGIC, id, key, sequence, kind, chunk)?;
        frames += 1;
    }
    Ok(frames)
}

/// Writes `entries`, which must be in strictly increasing key order, as a new run under
/// `directory`, synced but not yet listed anywhere. Returns the run's file identity.
pub(crate) fn write_run(
    fs: &dyn FileSystem,
    directory: &Path,
    key: &[u8; 32],
    entries: impl IntoIterator<Item = Result<Entry, StorageError>>,
    expected: u64,
) -> Result<FileId, StorageError> {
    let (id, mut file) = create_data_file(fs, directory, "run", RUN2_MAGIC)?;
    // The filter is sized from `expected`, an upper bound on the entries, and filled as they
    // stream past, so writing a run holds no per-key state. An entry count past the bound
    // only raises the false-positive rate.
    let bits = expected.max(1).saturating_mul(BLOOM_BITS_PER_KEY as u64);
    let mut bloom = vec![
        0u8;
        usize::try_from(bits.div_ceil(8))
            .map_err(|_| unavailable_message("run filter too large"))?
    ];
    let mut count = 0u64;
    let mut sequence = 0u64;
    let mut offset = FILE_HEADER as u64;
    let mut blocks = Vec::new();
    let mut block = Vec::with_capacity(BLOCK_BYTES + 1024);
    let mut first_key: Option<String> = None;
    let mut last: Option<String> = None;
    let flush = |block: &mut Vec<u8>,
                 first_key: &mut Option<String>,
                 file: &mut FileBox,
                 sequence: &mut u64,
                 offset: &mut u64,
                 blocks: &mut Vec<BlockRef>|
     -> Result<(), StorageError> {
        let Some(first) = first_key.take() else {
            return Ok(());
        };
        let start = *sequence;
        let before = file.stream_position().map_err(unavailable)?;
        let frames = write_frames(file, id, key, sequence, BLOCK, block)?;
        let bytes = file.stream_position().map_err(unavailable)? - before;
        blocks.push(BlockRef {
            first_key: first,
            offset: *offset,
            bytes,
            first_sequence: start,
            frames,
        });
        *offset += bytes;
        block.clear();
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
        for bit in probes(entry_key.as_bytes(), bits) {
            bloom[(bit / 8) as usize] |= 1 << (bit % 8);
        }
        // Keys of one group are adjacent, so a group is filed once, at its first key.
        if let Some(cut) = entry_key.find('\0') {
            let group = &entry_key.as_bytes()[..cut];
            if last
                .as_ref()
                .is_none_or(|last| last.as_bytes().get(..=cut) != entry_key.as_bytes().get(..=cut))
            {
                for bit in probes(group, bits) {
                    bloom[(bit / 8) as usize] |= 1 << (bit % 8);
                }
            }
        }
        count += 1;
        last = Some(entry_key);
        if block.len() >= BLOCK_BYTES {
            flush(
                &mut block,
                &mut first_key,
                &mut file,
                &mut sequence,
                &mut offset,
                &mut blocks,
            )?;
        }
    }
    flush(
        &mut block,
        &mut first_key,
        &mut file,
        &mut sequence,
        &mut offset,
        &mut blocks,
    )?;
    let mut index = Vec::new();
    index.extend_from_slice(&count.to_le_bytes());
    index.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
    for block in &blocks {
        put_bytes(&mut index, block.first_key.as_bytes());
        index.extend_from_slice(&block.offset.to_le_bytes());
        index.extend_from_slice(&block.bytes.to_le_bytes());
        index.extend_from_slice(&block.first_sequence.to_le_bytes());
        index.extend_from_slice(&block.frames.to_le_bytes());
    }
    put_bytes(&mut index, &bloom);
    // The filter's bit count; runs written before it was recorded used `entries * 10`.
    index.extend_from_slice(&bits.to_le_bytes());
    let index_sequence = sequence;
    let index_frames = write_frames(&mut file, id, key, &mut sequence, INDEX, &index)?;
    let mut footer = Vec::with_capacity(FOOTER_BYTES);
    footer.extend_from_slice(&offset.to_le_bytes());
    footer.extend_from_slice(&index_sequence.to_le_bytes());
    footer.extend_from_slice(&index_frames.to_le_bytes());
    footer.extend_from_slice(&(index.len() as u64).to_le_bytes());
    // The footer has a fixed size and a reserved sequence, so it is found from the file end.
    let bytes = encode_frame(RUN2_MAGIC, id, key, FOOTER_SEQUENCE, FOOTER, &footer)?;
    file.write_all(&bytes).map_err(unavailable)?;
    file.sync_all().map_err(unavailable)?;
    sync_directory(fs, directory)?;
    Ok(id)
}

/// Authenticates and decrypts one frame at the start of `bytes`, which must carry `kind` and
/// sequence `sequence`. Returns its plaintext and the bytes it took.
fn decode_frame(
    bytes: &[u8],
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
    aad.extend_from_slice(&file_header(RUN2_MAGIC, id));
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

/// Reads the `frames` frames starting at `offset` and returns their joined plaintext.
fn read_frames(
    file: &mut FileBox,
    id: FileId,
    key: &[u8; 32],
    offset: u64,
    first_sequence: u64,
    frames: u32,
    kind: u8,
) -> Result<Vec<u8>, StorageError> {
    file.seek(SeekFrom::Start(offset)).map_err(unavailable)?;
    let mut out = Vec::new();
    for n in 0..u64::from(frames) {
        match read_frame(file, RUN2_MAGIC, id, key, first_sequence + n)? {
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
    /// Opens a run: authenticates its footer and index and loads the index and filter.
    pub(crate) fn open(
        fs: Arc<dyn FileSystem>,
        directory: &Path,
        id: FileId,
        key: [u8; 32],
    ) -> Result<Self, StorageError> {
        let path = run_file(directory, id);
        let mut file = open_data_file(&*fs, &path, RUN2_MAGIC, id)?;
        let size = file.size().map_err(unavailable)?;
        let footer_frame = (FRAME_HEADER + FOOTER_BYTES + TAG_BYTES) as u64;
        if size < FILE_HEADER as u64 + footer_frame {
            return Err(corruption("run shorter than its footer"));
        }
        file.seek(SeekFrom::Start(size - footer_frame))
            .map_err(unavailable)?;
        let footer = match read_frame(&mut file, RUN2_MAGIC, id, &key, FOOTER_SEQUENCE)? {
            FrameRead::Frame(FOOTER, bytes) if bytes.len() == FOOTER_BYTES => bytes,
            _ => return Err(corruption("invalid run footer")),
        };
        let mut f = Reader(&footer);
        let (index_offset, index_sequence, index_frames, index_len) =
            (f.u64()?, f.u64()?, f.u32()?, f.u64()?);
        if index_offset >= size || index_len > size {
            return Err(corruption("run index out of bounds"));
        }
        let index = read_frames(
            &mut file,
            id,
            &key,
            index_offset,
            index_sequence,
            index_frames,
            INDEX,
        )?;
        if index.len() as u64 != index_len {
            return Err(corruption("run index length mismatch"));
        }
        let mut r = Reader(&index);
        let entries = r.u64()?;
        let count = r.u32()? as usize;
        let mut blocks = Vec::with_capacity(count.min(1 << 20));
        for _ in 0..count {
            let block = BlockRef {
                first_key: r.text()?,
                offset: r.u64()?,
                bytes: r.u64()?,
                first_sequence: r.u64()?,
                frames: r.u32()?,
            };
            if block.offset.saturating_add(block.bytes) > index_offset
                || blocks
                    .last()
                    .is_some_and(|prior: &BlockRef| prior.first_key >= block.first_key)
            {
                return Err(corruption("run index out of order"));
            }
            blocks.push(block);
        }
        let bloom = r.bytes()?.to_vec();
        let bloom_bits = if r.0.is_empty() {
            (bloom.len() as u64 * 8).min(entries.max(1) * BLOOM_BITS_PER_KEY as u64)
        } else {
            r.u64()?
        };
        if !r.0.is_empty()
            || bloom.is_empty()
            || bloom_bits == 0
            || bloom_bits > bloom.len() as u64 * 8
        {
            return Err(corruption("malformed run index"));
        }
        Ok(Self {
            file,
            id,
            key,
            blocks,
            bloom,
            bloom_bits,
            entries,
        })
    }

    pub(crate) fn entries(&self) -> u64 {
        self.entries
    }

    /// Keys the filter was sized for: an upper bound on the keys and groups it files, so a
    /// merge of runs sizes its own filter from theirs.
    pub(crate) fn filter_keys(&self) -> u64 {
        self.bloom_bits / BLOOM_BITS_PER_KEY as u64
    }

    /// False when the run holds neither `key` nor, for a group, any key in it.
    pub(crate) fn may_hold(&self, key: &str) -> bool {
        probes(key.as_bytes(), self.bloom_bits)
            .all(|bit| self.bloom[(bit / 8) as usize] & (1 << (bit % 8)) != 0)
    }

    fn block(&self, index: usize) -> Result<Vec<Entry>, StorageError> {
        let block = &self.blocks[index];
        let length = usize::try_from(block.bytes).map_err(|_| corruption("run block too large"))?;
        let mut raw = vec![0; length];
        if self
            .file
            .read_at(&mut raw, block.offset)
            .map_err(unavailable)?
            != length
        {
            return Err(corruption("run block cut short"));
        }
        let mut bytes = Vec::new();
        let mut at = 0;
        for n in 0..u64::from(block.frames) {
            let (plaintext, used) = decode_frame(
                &raw[at..],
                self.id,
                &self.key,
                block.first_sequence + n,
                BLOCK,
            )?;
            bytes.extend_from_slice(&plaintext);
            at += used;
        }
        if at != length {
            return Err(corruption("run block length mismatch"));
        }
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

    /// The block that would hold `key`: the last whose first key is not greater.
    fn block_for(&self, key: &str) -> Option<usize> {
        let after = self.blocks.partition_point(|b| b.first_key.as_str() <= key);
        after.checked_sub(1)
    }

    /// `Some(Some(value))` for a value, `Some(None)` for a tombstone, `None` if the run does
    /// not hold the key.
    pub(crate) fn get(&self, key: &str) -> Result<Option<Option<Vec<u8>>>, StorageError> {
        if !self.may_hold(key) {
            return Ok(None);
        }
        let Some(index) = self.block_for(key) else {
            return Ok(None);
        };
        Ok(self
            .block(index)?
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value))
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

    /// Entries within the bounds, in key order, read block by block and only as consumed.
    pub(crate) fn range_bounds(
        &self,
        low: std::ops::Bound<String>,
        high: std::ops::Bound<String>,
    ) -> impl Iterator<Item = Result<Entry, StorageError>> + '_ {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let first = match &low {
            Included(k) | Excluded(k) => self.block_for(k).unwrap_or(0),
            Unbounded => 0,
        };
        let below_high = move |key: &str, high: &std::ops::Bound<String>| match high {
            Included(h) => key <= h.as_str(),
            Excluded(h) => key < h.as_str(),
            Unbounded => true,
        };
        let block_high = high.clone();
        (first..self.blocks.len())
            .take_while(move |i| *i == first || below_high(&self.blocks[*i].first_key, &block_high))
            .flat_map(move |i| match self.block(i) {
                Ok(entries) => entries.into_iter().map(Ok).collect::<Vec<_>>(),
                Err(error) => vec![Err(error)],
            })
            .filter(move |entry| match entry {
                Ok((k, _)) => {
                    let above = match &low {
                        Included(l) => k >= l,
                        Excluded(l) => k > l,
                        Unbounded => true,
                    };
                    above && below_high(k, &high)
                }
                Err(_) => true,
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
    fn a_filter_sized_from_a_wrong_bound_never_hides_an_entry() {
        let (_sim, fs, dir) = disk();
        for expected in [1, 500, 1_000_000] {
            let written = entries(500);
            let id = write_run(
                &*fs,
                &dir,
                &[3; 32],
                written.clone().into_iter().map(Ok),
                expected,
            )
            .unwrap();
            let run = Run::open(fs.clone(), &dir, id, [3; 32]).unwrap();
            assert_eq!(run.entries(), 500, "the count is the actual one");
            for (key, value) in &written {
                assert_eq!(run.get(key).unwrap(), Some(value.clone()), "{expected}");
            }
        }
    }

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
        let id = write_run(
            &*fs,
            &dir,
            &[3; 32],
            written.clone().into_iter().map(Ok),
            10_000,
        )
        .unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert!(run.blocks.len() > 10, "large enough for many blocks");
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
        let id = write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok), 10_000).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert_eq!(run.get("a").unwrap(), Some(Some(big)));
        assert_eq!(run.get("b").unwrap(), Some(None));
    }

    #[test]
    fn a_changed_byte_or_a_wrong_key_refuses_to_read() {
        let (sim, fs, dir) = disk();
        let id = write_run(
            &*fs,
            &dir,
            &[3; 32],
            entries(500).into_iter().map(Ok),
            10_000,
        )
        .unwrap();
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
            let id = write_run(
                &*fs,
                &dir,
                &[3; 32],
                written.clone().into_iter().map(Ok),
                10_000,
            )
            .unwrap();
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
        assert!(write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok), 10_000).is_err());
    }

    #[test]
    fn the_filter_files_every_group_and_rules_out_most_absent_ones() {
        let (_, fs, dir) = disk();
        // 2,000 groups of one to three keys each, plus plain keys around them.
        let mut written: Vec<Entry> = (0..2_000)
            .flat_map(|g| (0..=g % 3).map(move |r| (format!("e{g:05}\0r{r}"), Some(vec![]))))
            .collect();
        written.push(("plain".to_owned(), Some(vec![1])));
        let groups = 2_000u64;
        let expected = written.len() as u64 + groups;
        let id = write_run(&*fs, &dir, &[3; 32], written.into_iter().map(Ok), expected).unwrap();
        let run = Run::open(fs, &dir, id, [3; 32]).unwrap();
        assert_eq!(run.filter_keys(), expected);
        for g in 0..2_000 {
            assert!(run.may_hold(&format!("e{g:05}")), "group {g} filed");
        }
        let false_positives = (2_000..12_000)
            .filter(|g| run.may_hold(&format!("e{g:05}")))
            .count();
        assert!(false_positives < 300, "{false_positives} of 10,000");
    }
}
