use super::*;
use std::ops::{Deref, DerefMut};

/// Record and index-entry identities. A persistent-map node holds dozens of them and is
/// copied on every write under a savepoint, so a copy must share the text, not duplicate it.
pub(super) type Identity = Arc<str>;
/// The canonical records, by identity: the one place the engine reads and writes rows.
///
/// Two layers. `cold` is the sorted runs the manifest names, newest first: the durable
/// records as of the last run checkpoint, on disk, read a block at a time, where a newer
/// run's entry or tombstone hides an older one's. `hot` holds the changes since, in memory;
/// a `None` there hides a record a run still holds. A read looks in `hot` first, then each
/// run in turn. Clones share both layers, so snapshots stay cheap and keep reading the runs
/// they began with even after a checkpoint replaces them.
///
/// Every access returns owned handles and every read is fallible: a failed read of a run
/// is an error, never a missing record.
#[derive(Clone, Default)]
pub(super) struct Records {
    hot: imbl::OrdMap<Identity, Option<Arc<StoredRow>>>,
    cold: Arc<[Arc<crate::storage::runs::Run>]>,
    /// `hot_estimate` summed over `hot`: what admission counts for records. Records on disk
    /// cost nothing here.
    hot_bytes: usize,
}

type Hot = imbl::OrdMap<Identity, Option<Arc<StoredRow>>>;

/// Admission estimate of one memory-layer entry. A tombstone costs its key and a map slot.
fn hot_estimate(key: &Identity, slot: &Option<Arc<StoredRow>>) -> usize {
    key.len().saturating_add(match slot {
        Some(row) => resident_estimate(row),
        None => 64,
    })
}
fn hot_total(hot: &Hot) -> usize {
    hot.iter().fold(0, |sum: usize, (k, slot)| {
        sum.saturating_add(hot_estimate(k, slot))
    })
}

impl std::fmt::Debug for Records {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Records")
            .field("hot", &self.hot.len())
            .field(
                "cold",
                &self
                    .cold
                    .iter()
                    .map(|run| run.entries())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// A snapshot holds the in-memory layer only; the runs are named by the manifest.
impl Serialize for Records {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.hot.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Records {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        // Older snapshots map identities to rows; a row reads as `Some`.
        Ok(Self::from_hot(Hot::deserialize(decoder)?, Arc::new([])))
    }
}

fn decode_row(bytes: &[u8]) -> Result<Arc<StoredRow>> {
    serde_json::from_slice(bytes)
        .map(Arc::new)
        .map_err(|_| Error::Corruption)
}

impl Records {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn from_hot(hot: Hot, cold: Arc<[Arc<crate::storage::runs::Run>]>) -> Self {
        Self {
            hot_bytes: hot_total(&hot),
            hot,
            cold,
        }
    }

    /// The one write to the memory layer, keeping `hot_bytes` exact.
    fn put_hot(&mut self, key: Identity, slot: Option<Option<Arc<StoredRow>>>) {
        let old = match slot {
            Some(slot) => {
                self.hot_bytes = self.hot_bytes.saturating_add(hot_estimate(&key, &slot));
                self.hot.insert(key.clone(), slot)
            }
            None => self.hot.remove(&key),
        };
        if let Some(old) = old {
            self.hot_bytes = self.hot_bytes.saturating_sub(hot_estimate(&key, &old));
        }
    }

    /// Admission estimate of the memory layer, tombstones included.
    pub(super) fn hot_bytes(&self) -> usize {
        self.hot_bytes
    }

    /// `hot_bytes` recomputed from the memory layer, for integrity checks.
    pub(super) fn hot_bytes_recomputed(&self) -> usize {
        hot_total(&self.hot)
    }

    /// Puts `runs` (newest first) under the memory layer, at open, before the log is
    /// replayed over it.
    pub(super) fn set_cold(&mut self, runs: Vec<Arc<crate::storage::runs::Run>>) {
        self.cold = runs.into();
    }

    /// The runs under the memory layer, newest first.
    pub(super) fn runs(&self) -> &[Arc<crate::storage::runs::Run>] {
        &self.cold
    }

    /// These records after a run checkpoint of `from`, an earlier version of them: `runs`
    /// hold what `from`'s memory layer did. What changed since `from` stays in memory over
    /// them, as do the rows `keep` selects. A record removed since `from` without a
    /// tombstone (there were no runs then) is in the new run, so it gets one.
    pub(super) fn rebased_since(
        &self,
        from: &Records,
        runs: Vec<Arc<crate::storage::runs::Run>>,
        mut keep: impl FnMut(&StoredRow) -> bool,
    ) -> Self {
        let unchanged = |key: &Identity, slot: &Option<Arc<StoredRow>>| {
            from.hot.get(key).is_some_and(|was| match (was, slot) {
                (Some(was), Some(now)) => Arc::ptr_eq(was, now),
                (None, None) => true,
                _ => false,
            })
        };
        let mut hot: Hot = self
            .hot
            .iter()
            .filter(|(key, slot)| {
                !unchanged(key, slot) || slot.as_ref().is_some_and(|row| keep(row))
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for key in from.hot.keys() {
            if !self.hot.contains_key(key) {
                hot.insert(key.clone(), None);
            }
        }
        Self::from_hot(hot, runs.into())
    }

    /// The memory layer, tombstones included, in identity order: what a run checkpoint
    /// writes out as its newest run.
    pub(super) fn hot_entries(
        &self,
    ) -> impl Iterator<Item = (&Identity, &Option<Arc<StoredRow>>)> + '_ {
        self.hot.iter()
    }

    /// Entries in the memory layer, tombstones included.
    pub(super) fn hot_len(&self) -> usize {
        self.hot.len()
    }

    /// The records changed since the last run checkpoint (every record before the first),
    /// removals left out.
    pub(super) fn changed(&self) -> impl Iterator<Item = (Identity, Arc<StoredRow>)> + '_ {
        self.hot
            .iter()
            .filter_map(|(k, slot)| slot.as_ref().map(|row| (k.clone(), row.clone())))
    }

    /// Fallible: a record kept on disk is read, and a failed read is an error, never a
    /// missing record (a constraint check that saw "absent" would admit a duplicate).
    pub(super) fn get(&self, key: &Identity) -> Result<Option<Arc<StoredRow>>> {
        if let Some(slot) = self.hot.get(key) {
            return Ok(slot.clone());
        }
        for run in self.cold.iter() {
            match run.get(key)? {
                Some(Some(bytes)) => return decode_row(&bytes).map(Some),
                // A newer run's tombstone hides the older runs' entries.
                Some(None) => return Ok(None),
                None => {}
            }
        }
        Ok(None)
    }
    pub(super) fn contains_key(&self, key: &Identity) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }
    /// Stores `row` and returns the record it replaced.
    pub(super) fn insert(
        &mut self,
        key: Identity,
        row: Arc<StoredRow>,
    ) -> Result<Option<Arc<StoredRow>>> {
        let old = self.get(&key)?;
        self.put_hot(key, Some(Some(row)));
        Ok(old)
    }
    /// Removes the record and returns it. Over a run, the removal is a tombstone.
    pub(super) fn remove(&mut self, key: &Identity) -> Result<Option<Arc<StoredRow>>> {
        let old = self.get(key)?;
        if !self.cold.is_empty() {
            if old.is_some() {
                self.put_hot(key.clone(), Some(None));
            }
        } else {
            self.put_hot(key.clone(), None);
        }
        Ok(old)
    }
    /// The number of records. A full pass over the runs; for status and previews.
    pub(super) fn len(&self) -> Result<usize> {
        let mut count = 0;
        for entry in self.iter() {
            entry?;
            count += 1;
        }
        Ok(count)
    }
    /// Records with identities in `range`, in identity order: the memory layer merged over
    /// the runs, newest first, tombstones hidden. Runs are read only as far as consumed.
    pub(super) fn range<R: std::ops::RangeBounds<Identity>>(
        &self,
        range: R,
    ) -> impl Iterator<Item = Result<(Identity, Arc<StoredRow>)>> + '_ {
        let owned = |bound: std::ops::Bound<&Identity>| bound.map(|k| k.to_string());
        let (low, high) = (owned(range.start_bound()), owned(range.end_bound()));
        let hot = self
            .hot
            .range((range.start_bound().cloned(), range.end_bound().cloned()))
            .map(|(k, v)| (k.clone(), v.clone()));
        let sources = self
            .cold
            .iter()
            .map(|run| {
                Box::new(run.range_bounds(low.clone(), high.clone())) as Box<dyn Iterator<Item = _>>
            })
            .collect();
        // Tombstones stay in the merge so they still hide the memory layer's absences; the
        // merge below drops them.
        let cold = crate::storage::runs::merge(sources, false).map(|e| e.map_err(Into::into));
        Merge {
            hot: hot.peekable(),
            cold: cold.peekable(),
        }
    }
    /// Every record, in identity order. A full pass; callers are rebuilds and checks. Record
    /// identities start with a hex digit; runs also hold receipts, under other prefixes.
    pub(super) fn iter(&self) -> impl Iterator<Item = Result<(Identity, Arc<StoredRow>)>> + '_ {
        self.range::<std::ops::Range<Identity>>(Identity::from("0")..Identity::from("g"))
    }
    pub(super) fn values(&self) -> impl Iterator<Item = Result<Arc<StoredRow>>> + '_ {
        self.iter().map(|entry| entry.map(|(_, row)| row))
    }
    #[cfg(test)]
    pub(super) fn keys(&self) -> impl Iterator<Item = Identity> + '_ {
        self.iter().map(|entry| entry.unwrap().0)
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
    /// Whether two handles share both layers, as after a clone with no write since.
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        self.hot.ptr_eq(&other.hot)
            && self.cold.len() == other.cold.len()
            && self
                .cold
                .iter()
                .zip(other.cold.iter())
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }
    /// Keeps only the in-memory records `keep` accepts. Tombstones stay; the run holds only
    /// durable records, which every caller keeps.
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&Identity, &Arc<StoredRow>) -> bool) {
        retain_map(&mut self.hot, |key, slot| {
            slot.as_ref().is_none_or(|row| keep(key, row))
        });
    }
}

/// The memory layer merged over the run: at equal identities the memory layer wins, and a
/// tombstone yields nothing.
struct Merge<
    H: Iterator<Item = (Identity, Option<Arc<StoredRow>>)>,
    C: Iterator<Item = Result<crate::storage::runs::Entry>>,
> {
    hot: std::iter::Peekable<H>,
    cold: std::iter::Peekable<C>,
}

impl<H, C> Iterator for Merge<H, C>
where
    H: Iterator<Item = (Identity, Option<Arc<StoredRow>>)>,
    C: Iterator<Item = Result<crate::storage::runs::Entry>>,
{
    type Item = Result<(Identity, Arc<StoredRow>)>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(Err(_)) = self.cold.peek() {
                return self.cold.next().map(|e| e.map(|_| unreachable!()));
            }
            let cold_key = self
                .cold
                .peek()
                .map(|e| e.as_ref().ok().unwrap().0.as_str());
            let hot_key = self.hot.peek().map(|(k, _)| k.as_ref());
            match (hot_key, cold_key) {
                (None, None) => return None,
                (Some(h), Some(c)) if h <= c => {
                    if h == c {
                        self.cold.next();
                    }
                    let (key, slot) = self.hot.next()?;
                    if let Some(row) = slot {
                        return Some(Ok((key, row)));
                    }
                }
                (Some(_), None) => {
                    let (key, slot) = self.hot.next()?;
                    if let Some(row) = slot {
                        return Some(Ok((key, row)));
                    }
                }
                _ => {
                    let (key, value) = match self.cold.next()? {
                        Ok(entry) => entry,
                        Err(error) => return Some(Err(error)),
                    };
                    if let Some(bytes) = value {
                        return Some(decode_row(&bytes).map(|row| (Identity::from(key), row)));
                    }
                }
            }
        }
    }
}

impl FromIterator<(Identity, Arc<StoredRow>)> for Records {
    fn from_iter<I: IntoIterator<Item = (Identity, Arc<StoredRow>)>>(iter: I) -> Self {
        Self::from_hot(
            iter.into_iter().map(|(k, v)| (k, Some(v))).collect(),
            Arc::new([]),
        )
    }
}
/// Derived index entries: unique claims, ordered and JSON-path index keys, graph adjacency and
/// text terms, each naming the records that hold it. Like `Records`, every access returns
/// owned handles (sets share structure, so a clone is cheap), so a disk-backed store can take
/// its place.
///
/// Held in memory whole, for every record on disk or not, so admission counts it: each
/// (entry, record) pair at `held_estimate`, summed in `bytes`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "AccessMap", into = "AccessMap")]
pub(super) struct Access(AccessMap, usize);
type AccessMap = imbl::OrdMap<Identity, imbl::OrdSet<Identity>>;

/// Admission estimate of one record holding one derived entry: both keys and the map slots.
pub(super) fn held_estimate(entry: &str, record: &str) -> usize {
    entry.len().saturating_add(record.len()).saturating_add(64)
}

impl From<AccessMap> for Access {
    fn from(map: AccessMap) -> Self {
        let bytes = map.iter().fold(0, |sum: usize, (entry, holders)| {
            holders.iter().fold(sum, |sum, record| {
                sum.saturating_add(held_estimate(entry, record))
            })
        });
        Self(map, bytes)
    }
}
impl From<Access> for AccessMap {
    fn from(access: Access) -> Self {
        access.0
    }
}

impl Access {
    pub(super) fn new() -> Self {
        Self::default()
    }
    /// Admission estimate of every entry held.
    pub(super) fn bytes(&self) -> usize {
        self.1
    }
    /// The records holding `entry`.
    pub(super) fn get(&self, entry: &str) -> Option<imbl::OrdSet<Identity>> {
        self.0.get(entry).cloned()
    }
    /// Entries in `range`, in order, with the records holding each.
    pub(super) fn range<R: std::ops::RangeBounds<Identity>>(
        &self,
        range: R,
    ) -> impl DoubleEndedIterator<Item = (Identity, imbl::OrdSet<Identity>)> + '_ {
        self.0.range(range).map(|(k, v)| (k.clone(), v.clone()))
    }
    /// Records that `record` holds `entry`.
    pub(super) fn add(&mut self, entry: Identity, record: Identity) {
        let size = held_estimate(&entry, &record);
        if self.0.entry(entry).or_default().insert(record).is_none() {
            self.1 = self.1.saturating_add(size);
        }
    }
    /// Records that `record` no longer holds `entry`; an entry nobody holds is dropped.
    pub(super) fn remove_reference(&mut self, entry: &str, record: &Identity) {
        let mut removed = false;
        let empty = self.0.get_mut(entry).is_some_and(|holders| {
            removed = holders.remove(record).is_some();
            holders.is_empty()
        });
        if removed {
            self.1 = self.1.saturating_sub(held_estimate(entry, record));
        }
        if empty {
            self.0.remove(entry);
        }
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    #[cfg(test)]
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
    pub(super) fn contains_key(&self, entry: &str) -> bool {
        self.0.contains_key(entry)
    }
    /// Every entry's holders, in entry order. A full pass, for checks.
    #[cfg(test)]
    pub(super) fn values(&self) -> impl Iterator<Item = imbl::OrdSet<Identity>> + '_ {
        self.0.values().cloned()
    }
}
pub(super) type TextStats = imbl::OrdMap<Identity, u64>;
type Schemas = BTreeMap<String, BTreeMap<u64, serde_json::Value>>;

/// Metadata is shared by ordinary writes; explicit metadata edits detach their own container.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Shared<T>(Arc<T>);
impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self::from(T::default())
    }
}
impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self(Arc::new(value))
    }
}
impl<A, T: FromIterator<A>> FromIterator<A> for Shared<T> {
    fn from_iter<I: IntoIterator<Item = A>>(iter: I) -> Self {
        Self::from(T::from_iter(iter))
    }
}
impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}
impl<T> AsRef<T> for Shared<T> {
    fn as_ref(&self) -> &T {
        self
    }
}
#[cfg(test)]
impl<T> Shared<T> {
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl<'a, T> IntoIterator for &'a Shared<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.as_ref().into_iter()
    }
}
impl<'a, T: Clone> IntoIterator for &'a mut Shared<T>
where
    &'a mut T: IntoIterator,
{
    type Item = <&'a mut T as IntoIterator>::Item;
    type IntoIter = <&'a mut T as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.deref_mut().into_iter()
    }
}

pub(super) fn default_namespaces() -> Shared<BTreeSet<String>> {
    crate::default_namespaces().into()
}
pub(super) fn deserialize_schemas<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> std::result::Result<Shared<Schemas>, D::Error> {
    crate::json::deserialize_schema_registry(decoder).map(Shared::from)
}

/// Retention scans borrow entries; only removals copy tree paths.
pub(super) fn retain_map<K: Ord + Clone, V: Clone>(
    map: &mut imbl::OrdMap<K, V>,
    mut keep: impl FnMut(&K, &V) -> bool,
) {
    let removed: Vec<_> = map
        .iter()
        .filter(|(key, value)| !keep(key, value))
        .map(|(key, _)| key.clone())
        .collect();
    for key in removed {
        map.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Counted {
        value: i32,
        copies: Arc<AtomicUsize>,
    }
    impl Clone for Counted {
        fn clone(&self) -> Self {
            self.copies.fetch_add(1, Ordering::Relaxed);
            Self {
                value: self.value,
                copies: self.copies.clone(),
            }
        }
    }
    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }
    impl Eq for Counted {}
    impl PartialOrd for Counted {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Counted {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.value.cmp(&other.value)
        }
    }

    #[test]
    fn large_data_maps_hot_postings_and_audit_copy_paths_instead_of_all_values() {
        let copies = Arc::new(AtomicUsize::new(0));
        let value = |n| Counted {
            value: n,
            copies: copies.clone(),
        };
        let map: imbl::OrdMap<i32, Counted> = (0..4096).map(|n| (n, value(n))).collect();
        copies.store(0, Ordering::Relaxed);
        let mut changed = map.clone();
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        changed.insert(2048, value(-1));
        assert!(
            copies.load(Ordering::Relaxed) < 512,
            "one update must not copy 4096 values"
        );
        assert_eq!(map[&2048].value, 2048);
        assert_eq!(changed[&2048].value, -1);
        let set: imbl::OrdSet<Counted> = (0..4096).map(value).collect();
        copies.store(0, Ordering::Relaxed);
        let mut posting = set.clone();
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        posting.remove(&value(2048));
        assert!(
            copies.load(Ordering::Relaxed) < 512,
            "a hot posting must not copy all references"
        );
        assert_eq!(set.len(), 4096);
        assert_eq!(posting.len(), 4095);
        let audit: imbl::Vector<Counted> = (0..4096).map(value).collect();
        copies.store(0, Ordering::Relaxed);
        let mut appended = audit.clone();
        assert_eq!(copies.load(Ordering::Relaxed), 0);
        appended.push_back(value(4096));
        assert!(
            copies.load(Ordering::Relaxed) < 512,
            "append must not copy the audit history"
        );
        assert_eq!(audit.len(), 4096);
        assert_eq!(appended.len(), 4097);
    }

    #[test]
    fn logical_collection_encodings_match_legacy_btree_and_vec_formats() {
        let legacy = BTreeMap::from([("z".to_owned(), 7), ("a".to_owned(), 1)]);
        let persistent: imbl::OrdMap<String, i32> = legacy.clone().into();
        assert_eq!(encode(&persistent).unwrap(), encode(&legacy).unwrap());
        let decoded: imbl::OrdMap<String, i32> =
            serde_json::from_slice(&encode(&legacy).unwrap()).unwrap();
        assert_eq!(persistent, decoded);
        let legacy_set = BTreeSet::from(["z".to_owned(), "a".to_owned()]);
        let set: imbl::OrdSet<String> = legacy_set.iter().cloned().collect();
        assert_eq!(encode(&set).unwrap(), encode(&legacy_set).unwrap());
        let vector: imbl::Vector<i32> = [1, 2, 3].into_iter().collect();
        assert_eq!(encode(&vector).unwrap(), encode(&vec![1, 2, 3]).unwrap());
        let metadata = Shared::from(legacy.clone());
        assert_eq!(encode(&metadata).unwrap(), encode(&legacy).unwrap());
        let decoded: Shared<BTreeMap<String, i32>> =
            serde_json::from_slice(&encode(&legacy).unwrap()).unwrap();
        assert_eq!(decoded.as_ref(), &legacy);
    }

    #[test]
    fn retention_preserves_sharing_when_nothing_expires() {
        let map: imbl::OrdMap<i32, i32> = (0..128).map(|n| (n, n)).collect();
        let mut retained = map.clone();
        retain_map(&mut retained, |_, _| true);
        assert!(map.ptr_eq(&retained));
        retain_map(&mut retained, |key, _| key % 2 == 0);
        assert_eq!(map.len(), 128);
        assert_eq!(retained.len(), 64);
    }
}

/// Bytes of record identities the recent-writes window keeps (the conflict-window share of
/// the 1 GB device budget).
pub(super) const RECENT_WRITE_BYTES: usize = 16 << 20;

/// Record identities written by recent commits, with the sequence of each one's latest write.
/// A transaction that read a key range checks it here at commit: a write in the range after
/// its snapshot is a conflict. Bounded: the oldest commits are forgotten first, and `floor`
/// says how far back the window is complete; a snapshot older than that cannot be cleared
/// and conflicts, as a table fence would. Held in memory only; no transaction outlives a
/// restart, so the window starts empty and complete at open.
#[derive(Debug, Clone, Default)]
pub(super) struct RecentWrites {
    keys: imbl::OrdMap<Identity, u64>,
    batches: imbl::OrdMap<u64, Arc<[Identity]>>,
    bytes: usize,
    floor: u64,
    budget: Option<usize>,
}

fn identity_cost(key: &Identity) -> usize {
    key.len().saturating_add(64)
}

impl RecentWrites {
    /// Records that the commit at `sequence` wrote `keys`.
    pub(super) fn record(&mut self, sequence: u64, keys: impl IntoIterator<Item = Identity>) {
        let keys: Arc<[Identity]> = keys.into_iter().collect();
        if keys.is_empty() {
            return;
        }
        for key in keys.iter() {
            self.bytes = self.bytes.saturating_add(identity_cost(key));
            self.keys.insert(key.clone(), sequence);
        }
        self.batches.insert(sequence, keys);
        let budget = self.budget.unwrap_or(RECENT_WRITE_BYTES);
        while self.bytes > budget {
            let Some((oldest, keys)) = self.batches.get_min().map(|(s, k)| (*s, k.clone())) else {
                break;
            };
            self.batches.remove(&oldest);
            for key in keys.iter() {
                self.bytes = self.bytes.saturating_sub(identity_cost(key));
                if self.keys.get(key) == Some(&oldest) {
                    self.keys.remove(key);
                }
            }
            self.floor = self.floor.max(oldest);
        }
    }

    /// Whether a record in `range` may have been written after sequence `since`: true for a
    /// known write, and when the window no longer reaches back to `since`.
    pub(super) fn written_since(
        &self,
        since: u64,
        range: (std::ops::Bound<Identity>, std::ops::Bound<Identity>),
    ) -> bool {
        self.floor > since || self.keys.range(range).any(|(_, written)| *written > since)
    }

    #[cfg(test)]
    pub(super) fn with_budget(budget: usize) -> Self {
        Self {
            budget: Some(budget),
            ..Self::default()
        }
    }
}

/// A request receipt as a run stores it: whole until it expires, then only its expiry time,
/// kept for the expired-id horizon so a late retry still learns its outcome is uncertain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) enum StoredReceipt {
    Live(CommitReceipt),
    Expired(u64),
}

/// What a request id names.
#[derive(Debug, Clone)]
pub(super) enum ReceiptLookup {
    /// Never seen, or forgotten past the horizon.
    New,
    Live(Arc<CommitReceipt>),
    /// Past its retention: the outcome of a retry is uncertain.
    Expired,
}

/// Run keys of receipts start with this; it sorts before the hex digits every record
/// identity starts with, so receipts and records share runs without mixing.
pub(super) const RECEIPT_PREFIX: &str = "!r:";

/// The run key of a receipt: a 128-bit digest of its scope, so expired markers stay small.
pub(super) fn receipt_run_key(scope: &str) -> String {
    format!(
        "{RECEIPT_PREFIX}{}",
        hex(&Sha256::digest(scope.as_bytes())[..16])
    )
}

/// Request receipts: those since the last run checkpoint in memory, the rest in the runs
/// the records use. Memory-only (volatile) receipts never leave memory.
#[derive(Clone, Default)]
pub(super) struct Receipts {
    hot: imbl::OrdMap<Identity, Arc<CommitReceipt>>,
    cold: Arc<[Arc<crate::storage::runs::Run>]>,
}

/// A snapshot holds the in-memory layer, in the format the whole map had before runs.
impl Serialize for Receipts {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.hot.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Receipts {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        Ok(Self {
            hot: imbl::OrdMap::deserialize(decoder)?,
            cold: Arc::new([]),
        })
    }
}

impl std::fmt::Debug for Receipts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Receipts")
            .field("hot", &self.hot.len())
            .field("runs", &self.cold.len())
            .finish()
    }
}

impl Receipts {
    pub(super) fn set_cold(&mut self, runs: &[Arc<crate::storage::runs::Run>]) {
        self.cold = runs.into();
    }

    /// These receipts after a run checkpoint of `from`, an earlier version of them: the
    /// durable receipts written since stay in memory with the memory-only ones.
    pub(super) fn rebased_since(
        &self,
        from: &Receipts,
        runs: &[Arc<crate::storage::runs::Run>],
    ) -> Self {
        Self {
            hot: self
                .hot
                .iter()
                .filter(|(k, r)| {
                    !r.durable || !from.hot.get(*k).is_some_and(|was| Arc::ptr_eq(was, r))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            cold: runs.into(),
        }
    }

    pub(super) fn insert(&mut self, scope: Identity, receipt: Arc<CommitReceipt>) {
        self.hot.insert(scope, receipt);
    }

    /// What `scope` names at `now`. Fallible: a failed run read is an error, never "new".
    pub(super) fn lookup(&self, scope: &str, now: u64) -> Result<ReceiptLookup> {
        let live = |r: Arc<CommitReceipt>| {
            if r.expires_unix > now {
                ReceiptLookup::Live(r)
            } else {
                ReceiptLookup::Expired
            }
        };
        if let Some(r) = self.hot.get(scope) {
            return Ok(live(r.clone()));
        }
        let key = receipt_run_key(scope);
        for run in self.cold.iter() {
            match run.get(&key)? {
                Some(Some(bytes)) => {
                    return match serde_json::from_slice(&bytes).map_err(|_| Error::Corruption)? {
                        StoredReceipt::Live(r) => Ok(live(Arc::new(r))),
                        StoredReceipt::Expired(_) => Ok(ReceiptLookup::Expired),
                    };
                }
                Some(None) => return Ok(ReceiptLookup::New),
                None => {}
            }
        }
        Ok(ReceiptLookup::New)
    }

    /// Durable receipts held in memory, as run entries in key order.
    pub(super) fn durable_entries(&self) -> Result<Vec<crate::storage::runs::Entry>> {
        let mut entries = self
            .hot
            .iter()
            .filter(|(_, r)| r.durable)
            .map(|(scope, r)| {
                let bytes = serde_json::to_vec(&StoredReceipt::Live(r.as_ref().clone()))
                    .map_err(|_| Error::Corruption)?;
                Ok((receipt_run_key(scope), Some(bytes)))
            })
            .collect::<Result<Vec<_>>>()?;
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    }

    /// Drops expired memory-only receipts; durable ones leave memory at the next checkpoint.
    /// Returns when the next memory-only receipt falls due.
    pub(super) fn prune_volatile(&mut self, now: u64) -> u64 {
        retain_map(&mut self.hot, |_, r| r.durable || r.expires_unix > now);
        self.hot
            .values()
            .filter(|r| !r.durable)
            .map(|r| r.expires_unix)
            .min()
            .unwrap_or(u64::MAX)
            .max(now.saturating_add(1))
    }

    #[cfg(test)]
    pub(super) fn hot_len(&self) -> usize {
        self.hot.len()
    }
}

/// A run entry rewritten by a merge at `now`: a live receipt past its retention becomes an
/// expired marker, and a marker past `horizon` seconds after expiry is dropped. Record
/// entries pass unchanged.
pub(super) fn age_receipt(
    entry: crate::storage::runs::Entry,
    now: u64,
    horizon: u64,
) -> Result<Option<crate::storage::runs::Entry>> {
    let (key, Some(bytes)) = &entry else {
        return Ok(Some(entry));
    };
    if !key.starts_with(RECEIPT_PREFIX) {
        return Ok(Some(entry));
    }
    let expires = match serde_json::from_slice(bytes).map_err(|_| Error::Corruption)? {
        StoredReceipt::Live(r) if r.expires_unix > now => return Ok(Some(entry)),
        StoredReceipt::Live(r) => r.expires_unix,
        StoredReceipt::Expired(expires) => expires,
    };
    if expires.saturating_add(horizon) <= now {
        return Ok(None);
    }
    let marker =
        serde_json::to_vec(&StoredReceipt::Expired(expires)).map_err(|_| Error::Corruption)?;
    Ok(Some((key.clone(), Some(marker))))
}

impl Receipts {
    /// Keeps only durable receipts in memory (what survives a restart).
    pub(super) fn retain_durable(&mut self) {
        retain_map(&mut self.hot, |_, r| r.durable);
    }
    /// Whether two handles share both layers.
    #[cfg(test)]
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        self.hot.ptr_eq(&other.hot) && Arc::ptr_eq(&self.cold, &other.cold)
    }
}
