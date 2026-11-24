//! Read-only server-process samples. No queries, record contents, or samples are persisted.
use db_core::{CollectionUsage, ResourceSample};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Pid, ProcessRefreshKind,
    ProcessesToUpdate, System,
};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const FOOTPRINT_INTERVAL: Duration = Duration::from_secs(10);
/// Collection sizes come from a walk of every record, which reads and decrypts the ones
/// kept in runs: repeated only after a commit, and then at most this often.
const COLLECTION_INTERVAL: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 100_000;
const MAX_SCAN_TIME: Duration = Duration::from_millis(250);

fn available_ram(total: u64, used: u64, free: u64, available: u64) -> Option<u64> {
    // sysinfo retains zero-initialized VM counters when a platform refresh is unavailable.
    // A measured zero available value is valid once other VM counters establish a sample.
    (total > 0 && available <= total && (used > 0 || free > 0 || available > 0))
        .then_some(available)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Footprint {
    database: u64,
    wal: u64,
    checkpoints: u64,
}

pub(crate) struct Sampler {
    system: System,
    disks: Disks,
    pid: Option<Pid>,
    data_dir: PathBuf,
    admission_limit: u64,
    cpu_observed: bool,
    last_sample: Option<Instant>,
    cached_sample: ResourceSample,
    last_footprint: Option<Instant>,
    footprint: Option<Footprint>,
    /// The last collection walk: the commit sequence it saw, when, and its result.
    collections: Option<(u64, Instant, Vec<CollectionUsage>)>,
}

impl Sampler {
    pub(crate) fn new(data_dir: PathBuf, admission_limit: usize) -> Self {
        let mut system = System::new();
        system.refresh_cpu_list(CpuRefreshKind::nothing());
        Self {
            system,
            disks: Disks::new(),
            pid: sysinfo::get_current_pid().ok(),
            data_dir,
            admission_limit: u64::try_from(admission_limit).unwrap_or(u64::MAX),
            cpu_observed: false,
            last_sample: None,
            cached_sample: ResourceSample::default(),
            last_footprint: None,
            footprint: None,
            collections: None,
        }
    }

    /// Collection sizes as of commit `sequence`. The last walk is reused while nothing has
    /// committed since, and while commits arrive it is repeated at most every
    /// `COLLECTION_INTERVAL`, so a write-heavy database reports sizes up to that old.
    // ponytail: a periodic whole-database walk; per-table running totals kept at commit
    // would make sizes exact and free, at the cost of a persisted format change.
    pub(crate) fn collections<E>(
        &mut self,
        sequence: u64,
        now: Instant,
        walk: impl FnOnce() -> Result<Vec<CollectionUsage>, E>,
    ) -> Result<Vec<CollectionUsage>, E> {
        if let Some((seen, at, usage)) = &self.collections
            && (*seen == sequence || now.saturating_duration_since(*at) < COLLECTION_INTERVAL)
        {
            return Ok(usage.clone());
        }
        let usage = walk()?;
        self.collections = Some((sequence, now, usage.clone()));
        Ok(usage)
    }

    pub(crate) fn sample(&mut self) -> ResourceSample {
        self.sample_at(Instant::now())
    }

    fn sample_at(&mut self, now: Instant) -> ResourceSample {
        if self
            .last_sample
            .is_some_and(|last| now.saturating_duration_since(last) < SAMPLE_INTERVAL)
        {
            return self.cached_sample.clone();
        }
        self.system
            .refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        let process_refreshed = self.pid.is_some_and(|pid| {
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            ) != 0
        });
        let process = self.pid.and_then(|pid| self.system.process(pid));
        let cpu_percent = process
            .filter(|_| self.cpu_observed && process_refreshed)
            .map(|process| process.cpu_usage())
            .filter(|usage| usage.is_finite() && *usage >= 0.0);
        let rss_bytes = process
            .filter(|_| process_refreshed)
            .map(|process| process.memory())
            .filter(|memory| *memory > 0);
        self.cpu_observed = process_refreshed;

        self.disks
            .refresh_specifics(true, DiskRefreshKind::nothing().with_storage());
        let capacity = regular_directory(&self.data_dir)
            .and_then(|()| self.data_dir.canonicalize())
            .ok()
            .and_then(|directory| {
                self.disks
                    .list()
                    .iter()
                    .filter(|disk| directory.starts_with(disk.mount_point()))
                    .max_by_key(|disk| disk.mount_point().components().count())
                    .filter(|disk| disk.total_space() > 0)
                    .map(|disk| (disk.total_space(), disk.available_space()))
            });
        if self
            .last_footprint
            .is_none_or(|last| now.saturating_duration_since(last) >= FOOTPRINT_INTERVAL)
        {
            self.footprint = measure_directory(&self.data_dir, MAX_ENTRIES).ok();
            self.last_footprint = Some(now);
        }
        let total_memory = self.system.total_memory();
        let logical_cores = self.system.cpus().len();
        let sample = ResourceSample {
            sampled_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
                .unwrap_or_default(),
            cpu_percent,
            logical_cores: (logical_cores > 0).then_some(logical_cores),
            rss_bytes,
            system_total_bytes: (total_memory > 0).then_some(total_memory),
            system_available_bytes: available_ram(
                total_memory,
                self.system.used_memory(),
                self.system.free_memory(),
                self.system.available_memory(),
            ),
            admission_limit_bytes: self.admission_limit,
            disk_total_bytes: capacity.map(|(total, _)| total),
            disk_available_bytes: capacity.map(|(_, available)| available),
            database_bytes: self.footprint.map(|usage| usage.database),
            wal_bytes: self.footprint.map(|usage| usage.wal),
            checkpoint_bytes: self.footprint.map(|usage| usage.checkpoints),
            ..ResourceSample::default()
        };
        self.cached_sample = sample.clone();
        self.last_sample = Some(now);
        sample
    }
}

fn regular_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "database directory must be a directory, not a symlink",
        ))
    }
}

// Apparent regular-file bytes, not allocated blocks. Symlink targets are never measured.
fn measure_directory(root: &Path, limit: usize) -> io::Result<Footprint> {
    regular_directory(root)?;
    let started = Instant::now();
    let mut pending = vec![root.to_path_buf()];
    let mut entries = 0usize;
    let mut usage = Footprint::default();
    while let Some(directory) = pending.pop() {
        // Check again before opening so ordinary replacement with a symlink fails closed.
        regular_directory(&directory)?;
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            entries = entries
                .checked_add(1)
                .filter(|count| *count <= limit)
                .ok_or_else(|| io::Error::other("database footprint entry limit"))?;
            if started.elapsed() > MAX_SCAN_TIME {
                return Err(io::Error::other("database footprint time limit"));
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            let kind = metadata.file_type();
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                usage.database = usage
                    .database
                    .checked_add(metadata.len())
                    .ok_or_else(|| io::Error::other("database footprint overflow"))?;
                let first = path
                    .strip_prefix(root)
                    .ok()
                    .and_then(|path| path.components().next());
                let target = match first.map(|part| part.as_os_str()) {
                    Some(name) if name == "wal" => Some(&mut usage.wal),
                    Some(name) if name == "runs" => Some(&mut usage.checkpoints),
                    _ => None,
                };
                if let Some(bytes) = target {
                    *bytes = bytes
                        .checked_add(metadata.len())
                        .ok_or_else(|| io::Error::other("database footprint overflow"))?;
                }
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported database directory entry",
                ));
            }
        }
    }
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collection_sizes_are_walked_again_only_after_a_commit_and_an_interval() {
        let mut sampler = Sampler::new(PathBuf::from("."), 0);
        let start = Instant::now();
        let mut walks = 0;
        let mut at = |sampler: &mut Sampler, sequence, after: Duration| {
            sampler
                .collections(sequence, start + after, || {
                    walks += 1;
                    Ok::<_, ()>(vec![CollectionUsage {
                        records: sequence,
                        ..CollectionUsage::default()
                    }])
                })
                .unwrap()[0]
                .records
        };
        assert_eq!(at(&mut sampler, 1, Duration::ZERO), 1);
        // Nothing committed: never walked again, however long it has been.
        assert_eq!(at(&mut sampler, 1, COLLECTION_INTERVAL * 10), 1);
        // A commit inside the interval keeps the last walk.
        assert_eq!(at(&mut sampler, 2, COLLECTION_INTERVAL / 2), 1);
        // A commit after the interval walks again.
        assert_eq!(at(&mut sampler, 2, COLLECTION_INTERVAL), 2);
        assert_eq!(walks, 2);
        // A failed walk is reported and leaves the last result in place.
        let failed = sampler.collections(3, start + COLLECTION_INTERVAL * 3, || Err("io"));
        assert_eq!(failed.unwrap_err(), "io");
        let kept = sampler
            .collections::<()>(2, start, || unreachable!())
            .unwrap();
        assert_eq!(kept[0].records, 2);
    }

    #[test]
    fn unavailable_vm_counters_are_distinct_from_a_measured_zero_available() {
        assert_eq!(available_ram(1024, 0, 0, 0), None);
        assert_eq!(available_ram(1024, 1024, 0, 0), Some(0));
        assert_eq!(available_ram(1024, 700, 100, 324), Some(324));
        assert_eq!(available_ram(1024, 700, 100, 2048), None);
        assert_eq!(available_ram(0, 0, 0, 0), None);
    }

    #[test]
    fn footprint_counts_each_file_once_and_separates_wal_and_checkpoints() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join("wal/nested")).unwrap();
        fs::create_dir(directory.path().join("runs")).unwrap();
        fs::write(directory.path().join("CURRENT"), b"root").unwrap();
        fs::write(directory.path().join("wal/nested/segment"), b"wal").unwrap();
        fs::write(directory.path().join("runs/snapshot"), b"checkpoint").unwrap();
        assert_eq!(
            measure_directory(directory.path(), MAX_ENTRIES).unwrap(),
            Footprint {
                database: 17,
                wal: 3,
                checkpoints: 10
            }
        );
        assert!(measure_directory(directory.path(), 2).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn footprint_never_follows_file_directory_or_root_symlinks() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("private"), b"outside").unwrap();
        fs::write(directory.path().join("inside"), b"one").unwrap();
        symlink(
            outside.path().join("private"),
            directory.path().join("file"),
        )
        .unwrap();
        symlink(outside.path(), directory.path().join("directory")).unwrap();
        symlink(directory.path(), directory.path().join("cycle")).unwrap();
        assert_eq!(
            measure_directory(directory.path(), MAX_ENTRIES)
                .unwrap()
                .database,
            3
        );
        assert!(measure_directory(&directory.path().join("directory"), MAX_ENTRIES).is_err());
    }

    #[test]
    fn samples_cache_one_second_and_footprint_ten_seconds() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("record"), b"one").unwrap();
        let mut sampler = Sampler::new(directory.path().to_path_buf(), 1024);
        let first = sampler.sample();
        let now = sampler.last_sample.unwrap();
        assert_eq!(first.cpu_percent, None);
        assert_eq!(first.admission_limit_bytes, 1024);
        assert_eq!(first.database_bytes, Some(3));
        fs::write(directory.path().join("record"), b"longer").unwrap();
        let immediate = sampler.sample_at(now + Duration::from_millis(500));
        assert_eq!(immediate.sampled_unix_ms, first.sampled_unix_ms);
        assert_eq!(immediate.database_bytes, Some(3));
        let second = sampler.sample_at(now + Duration::from_secs(2));
        assert_eq!(second.database_bytes, Some(3));
        let later = sampler.sample_at(now + Duration::from_secs(11));
        assert_eq!(later.database_bytes, Some(6));
    }

    #[test]
    fn missing_directory_is_unavailable_and_recovers_after_cache_expiry() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("missing");
        let mut sampler = Sampler::new(root.clone(), 2048);
        let now = Instant::now();
        let unavailable = sampler.sample_at(now);
        assert_eq!(unavailable.database_bytes, None);
        assert_eq!(unavailable.wal_bytes, None);
        assert_eq!(unavailable.checkpoint_bytes, None);
        assert_eq!(unavailable.disk_total_bytes, None);
        fs::create_dir(&root).unwrap();
        fs::write(root.join("data"), b"data").unwrap();
        let restored = sampler.sample_at(now + Duration::from_secs(11));
        assert_eq!(restored.database_bytes, Some(4));
    }
}
