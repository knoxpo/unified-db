use super::*;
use std::ops::{Deref, DerefMut};

/// Record and index-entry identities. A persistent-map node holds dozens of them and is
/// copied on every write under a savepoint, so a copy must share the text, not duplicate it.
pub(super) type Identity = Arc<str>;
pub(super) type Records = imbl::OrdMap<Identity, Arc<StoredRow>>;
pub(super) type Access = imbl::OrdMap<Identity, imbl::OrdSet<Identity>>;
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

pub(super) fn retain_audit(
    audit: &mut imbl::Vector<Arc<AuditEvent>>,
    mut keep: impl FnMut(&AuditEvent) -> bool,
) {
    let removed: Vec<_> = audit
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (!keep(value)).then_some(index))
        .collect();
    for index in removed.into_iter().rev() {
        audit.remove(index);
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
    fn retention_preserves_sharing_when_nothing_expires_and_keeps_nonmonotonic_order() {
        let map: imbl::OrdMap<i32, i32> = (0..128).map(|n| (n, n)).collect();
        let mut retained = map.clone();
        retain_map(&mut retained, |_, _| true);
        assert!(map.ptr_eq(&retained));
        retain_map(&mut retained, |key, _| key % 2 == 0);
        assert_eq!(map.len(), 128);
        assert_eq!(retained.len(), 64);
        let audit: imbl::Vector<_> = (0..128)
            .map(|n| AuditEvent {
                principal: "p".into(),
                tenant: "t".into(),
                operation: "commit".into(),
                sequence: n,
                success: true,
                timestamp_unix: if n % 2 == 0 { 0 } else { 10 },
            })
            .map(Arc::new)
            .collect();
        let mut retained = audit.clone();
        retain_audit(&mut retained, |_| true);
        assert!(audit.ptr_eq(&retained));
        retain_audit(&mut retained, |event| event.timestamp_unix > 0);
        assert_eq!(audit.len(), 128);
        assert_eq!(
            retained
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            (0..128).filter(|n| n % 2 == 1).collect::<Vec<_>>()
        );
    }
}
