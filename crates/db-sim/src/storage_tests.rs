use crate::Seeded;
use db_core::storage::{FaultPoint, Recovery, StorageError, Store};
use std::path::Path;

fn batch(seed: u64, transaction: u64) -> Vec<u8> {
    let mut random = Seeded::new(seed ^ transaction.wrapping_mul(17));
    let mut bytes = b"sim-normalized-batch-v1".to_vec();
    bytes.extend_from_slice(&transaction.to_be_bytes());
    // One opaque transaction carries four namespace mutations. Exact payload
    // equality checks that recovery never publishes a partial batch.
    for namespace in ["row", "json", "adjacency", "text"] {
        bytes.extend_from_slice(namespace.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(&random.next_u64().to_be_bytes());
        let padding = random.choose(512);
        bytes.extend((0..padding).map(|_| random.next_u64() as u8));
    }
    bytes
}

fn snapshot(batches: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = (batches.len() as u32).to_be_bytes().to_vec();
    for batch in batches {
        bytes.extend_from_slice(&(batch.len() as u32).to_be_bytes());
        bytes.extend_from_slice(batch);
    }
    bytes
}

fn decode_snapshot(bytes: &[u8]) -> Vec<Vec<u8>> {
    fn next_u32(bytes: &[u8], offset: &mut usize) -> usize {
        let value = u32::from_be_bytes(bytes[*offset..*offset + 4].try_into().unwrap());
        *offset += 4;
        value as usize
    }
    let mut offset = 0;
    let count = next_u32(bytes, &mut offset);
    let mut batches = Vec::with_capacity(count);
    for _ in 0..count {
        let len = next_u32(bytes, &mut offset);
        batches.push(bytes[offset..offset + len].to_vec());
        offset += len;
    }
    assert_eq!(
        offset,
        bytes.len(),
        "snapshot contains an unexpected suffix"
    );
    batches
}

fn recovered(recovery: Recovery) -> Vec<Vec<u8>> {
    let mut batches = recovery
        .checkpoint
        .map(|bytes| decode_snapshot(&bytes))
        .unwrap_or_default();
    batches.extend(recovery.batches);
    batches
}

fn reopen(path: &Path, key: [u8; 32]) -> (Store, Vec<Vec<u8>>) {
    let (store, recovery) = Store::open(path, key).unwrap();
    (store, recovered(recovery))
}

#[test]
fn storage_crash_matrix_1000_seeded_cycles() {
    let directory = tempfile::tempdir().unwrap();
    let key = [0x71; 32];
    let faults = [
        None,
        Some(FaultPoint::BeforeAppend),
        Some(FaultPoint::MidFrame),
        Some(FaultPoint::BeforeSync),
        Some(FaultPoint::AfterSync),
    ];
    let mut coverage = [0; 5];
    for seed in 1..=1_000 {
        let mut random = Seeded::new(seed);
        let path = directory.path().join(seed.to_string());
        let (mut store, records) = reopen(&path, key);
        assert!(records.is_empty());
        let acknowledged = batch(seed, 1);
        store.append(&acknowledged).unwrap();
        let candidate = batch(seed, 2);
        let choice = random.choose(faults.len());
        coverage[choice] += 1;
        let fault = faults[choice];
        store.set_fault(fault);
        let outcome = store.append(&candidate);
        match fault {
            None => assert!(outcome.is_ok(), "seed {seed}"),
            Some(FaultPoint::BeforeAppend) => {
                assert!(
                    matches!(outcome, Err(StorageError::Unavailable(_))),
                    "seed {seed}"
                );
            }
            _ => {
                assert!(
                    matches!(outcome, Err(StorageError::CommitUnknown)),
                    "seed {seed}"
                );
                assert!(
                    store.is_poisoned(),
                    "unknown outcome did not stop writes: seed {seed}"
                );
                assert!(store.append(b"must-not-append").is_err());
            }
        }
        drop(store);
        let (mut store, records) = reopen(&path, key);
        assert_eq!(
            records.first(),
            Some(&acknowledged),
            "acknowledged loss: seed {seed}"
        );
        match fault {
            None | Some(FaultPoint::AfterSync) => {
                assert_eq!(records, vec![acknowledged, candidate], "seed {seed}");
            }
            Some(FaultPoint::BeforeAppend | FaultPoint::MidFrame) => {
                assert_eq!(records, vec![acknowledged], "seed {seed}");
            }
            Some(FaultPoint::BeforeSync) => {
                assert!(
                    records == vec![acknowledged.clone()]
                        || records == vec![acknowledged, candidate],
                    "seed {seed}"
                );
            }
            _ => unreachable!(),
        }
        let mut expected = records;
        let tail = batch(seed, 3);
        store.append(&tail).unwrap();
        expected.push(tail);

        // Both installed and uninstalled manifest paths must preserve the same
        // logical history. Vary generation and backup work across seeds.
        if seed % 10 == 0 {
            let fault = if random.choose(2) == 0 {
                FaultPoint::BeforeManifestInstall
            } else {
                FaultPoint::AfterManifestInstall
            };
            store.set_fault(Some(fault));
            assert!(
                store.checkpoint(&snapshot(&expected)).is_err(),
                "seed {seed}"
            );
        } else {
            store.checkpoint(&snapshot(&expected)).unwrap();
        }
        drop(store);
        let (mut store, actual) = reopen(&path, key);
        assert_eq!(actual, expected, "checkpoint history changed: seed {seed}");
        if seed % 100 == 0 {
            let destination = directory.path().join(format!("backup-{seed}"));
            store.backup(&destination).unwrap();
            let (_, restored) = reopen(&destination, key);
            assert_eq!(restored, expected, "backup history changed: seed {seed}");
        }
    }
    assert!(
        coverage.iter().all(|count| *count > 100),
        "fault coverage: {coverage:?}"
    );
}

#[test]
fn large_normalized_batch_round_trips_across_storage_chunks() {
    let directory = tempfile::tempdir().unwrap();
    let key = [0x42; 32];
    let (mut store, _) = reopen(directory.path(), key);
    let mut payload = vec![0u8; 2 * 1024 * 1024 + 137];
    let mut random = Seeded::new(0x1234);
    for chunk in payload.chunks_mut(8) {
        let bytes = random.next_u64().to_be_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    store.append(&payload).unwrap();
    drop(store);
    let (_, restored) = reopen(directory.path(), key);
    assert_eq!(restored, vec![payload]);
}
