//! Shared restore machinery. Small/preflight runs never certify the full profile.
use db_core::{Column, DataType, Database, Limits, Row, StoragePolicy, Table, Value};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const GIB: u64 = 1024 * 1024 * 1024;
const KEY: [u8; 32] = [0x1f; 32];
const SEED: u64 = 0xd134_2543_de82_ef95;
const VOLATILE_ROWS: usize = 4;

pub(crate) struct Config {
    pub rows: usize,
    pub payload_bytes: usize,
    pub verify_chunk_rows: usize,
    pub verify_pause_ms: u64,
    pub limits: Limits,
    root: PathBuf,
    result_file: Option<PathBuf>,
    full: bool,
    preflight_only: bool,
    preserve: bool,
    seed: u64,
    chunk_rows: usize,
    storage_label: String,
}
impl Config {
    pub fn small(root: PathBuf) -> Self {
        Self {
            rows: 32,
            payload_bytes: 4096,
            verify_chunk_rows: 8,
            verify_pause_ms: 0,
            limits: Limits::default(),
            root,
            result_file: None,
            full: false,
            preflight_only: false,
            preserve: false,
            seed: SEED,
            chunk_rows: 8,
            storage_label: "unverified development filesystem".into(),
        }
    }
    pub fn full_from_environment() -> Result<Self> {
        Ok(Self {
            rows: 10 * 1024,
            payload_bytes: 1024 * 1024,
            chunk_rows: 32,
            verify_chunk_rows: 32,
            verify_pause_ms: 0,
            limits: Limits {
                instance_bytes: Some(32 * GIB as usize),
                ..Limits::default()
            },
            root: std::env::var_os("UDB_10GIB_ROOT")
                .ok_or("UDB_10GIB_ROOT must name an existing work directory")?
                .into(),
            result_file: std::env::var_os("UDB_10GIB_RESULT_FILE").map(Into::into),
            full: true,
            preflight_only: env_flag("UDB_10GIB_PREFLIGHT_ONLY")?,
            preserve: true,
            seed: env_number("UDB_10GIB_SEED", SEED)?,
            storage_label: std::env::var("UDB_10GIB_STORAGE_LABEL")
                .unwrap_or_else(|_| "unverified; no SSD assertion inferred".into()),
        })
    }
    pub fn small_from_environment() -> Result<Self> {
        let mut c = Self::small(
            std::env::var_os("UDB_SMALL_FIXTURE_ROOT")
                .map(Into::into)
                .unwrap_or_else(std::env::temp_dir),
        );
        c.rows = env_number("UDB_SMALL_FIXTURE_ROWS", c.rows)?;
        c.payload_bytes = env_number("UDB_SMALL_FIXTURE_PAYLOAD_BYTES", c.payload_bytes)?;
        c.chunk_rows = env_number("UDB_SMALL_FIXTURE_CHUNK_ROWS", c.chunk_rows)?;
        c.verify_chunk_rows =
            env_number("UDB_SMALL_FIXTURE_VERIFY_CHUNK_ROWS", c.verify_chunk_rows)?;
        c.seed = env_number("UDB_SMALL_FIXTURE_SEED", c.seed)?;
        c.result_file = std::env::var_os("UDB_SMALL_FIXTURE_RESULT_FILE").map(Into::into);
        c.preserve = c.result_file.is_some();
        if c.rows == 0
            || c.rows > 10240
            || !(64..=1024 * 1024).contains(&c.payload_bytes)
            || c.logical_bytes() > GIB
            || !(1..=32).contains(&c.chunk_rows)
            || !(1..=32).contains(&c.verify_chunk_rows)
        {
            return Err("small fixture requires 1..10240 rows, 64..1048576 bytes/row, at most 1 GiB total, and chunks 1..32".into());
        }
        c.limits.instance_bytes =
            Some((c.logical_bytes() * 2 + 64 * 1024 * 1024).max(256 * 1024 * 1024) as usize);
        Ok(c)
    }
    pub fn logical_bytes(&self) -> u64 {
        (self.rows as u64).saturating_mul(self.payload_bytes as u64)
    }
}
fn env_number<T: std::str::FromStr>(name: &str, default: T) -> Result<T> {
    match std::env::var(name) {
        Ok(v) => v.parse().map_err(|_| format!("invalid {name}").into()),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(e) => Err(e.into()),
    }
}
fn env_flag(name: &str) -> Result<bool> {
    match std::env::var(name).as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("0") | Ok("false") => Ok(false),
        Ok("1") | Ok("true") => Ok(true),
        _ => Err(format!("{name} must be 0/1 or false/true").into()),
    }
}

#[derive(Clone, Debug, Serialize)]
struct MemoryConstraint {
    path: String,
    capacity_bytes: u64,
    current_bytes: Option<u64>,
}
#[derive(Debug, Serialize)]
struct Preflight {
    os: String,
    architecture: String,
    release_build: bool,
    host_memory_bytes: Option<u64>,
    host_available_bytes: Option<u64>,
    memory_measurement: String,
    cgroup_constraints: Vec<MemoryConstraint>,
    effective_capacity_bytes: Option<u64>,
    capacity_is_lower_bound: bool,
    effective_available_bytes: Option<u64>,
    required_capacity_bytes: u64,
    required_available_bytes: u64,
    disk_available_bytes: u64,
    required_disk_bytes: u64,
    df: String,
    failures: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct FileCheck {
    path: String,
    bytes: u64,
    sha256: String,
}
#[derive(Debug, Serialize)]
struct Progress {
    phase: String,
    elapsed_seconds: f64,
    loaded_rows: usize,
    verified_rows: usize,
    rss_bytes: Option<u64>,
    peak_rss_bytes: Option<u64>,
}
#[derive(Debug, Serialize)]
pub(crate) struct Report {
    format_version: u32,
    profile: String,
    pub status: String,
    work_directory: String,
    evidence_directory: String,
    storage_label: String,
    full_reference: bool,
    preflight_only: bool,
    seed: u64,
    payload_bytes_per_row: usize,
    target_rows: usize,
    target_logical_bytes: u64,
    loaded_rows: usize,
    loaded_bytes: u64,
    pub verified_rows: usize,
    pub verified_bytes: u64,
    pub verified_transactions: usize,
    volatile_source_rows: usize,
    pub volatile_restored_rows: Option<usize>,
    pub expected_digest: Option<String>,
    pub actual_digest: Option<String>,
    backup_inventory: Vec<FileCheck>,
    pub backup_unchanged: bool,
    preflight: Option<Preflight>,
    pub timings: BTreeMap<String, f64>,
    phases: Vec<Progress>,
    limits: Limits,
    error: Option<String>,
    claim: String,
}
struct RowCheck {
    index: usize,
    bytes: usize,
    digest: [u8; 32],
}
struct Runner {
    config: Config,
    report: Report,
    started: Instant,
    work: PathBuf,
    evidence: PathBuf,
    result_file: PathBuf,
    progress: File,
    report_sequence: usize,
}

pub(crate) fn execute(mut config: Config) -> Result<Report> {
    ensure(config.root.is_dir(), "fixture root must already exist")?;
    config.root = fs::canonicalize(&config.root)?;
    let temporary = tempfile::Builder::new()
        .prefix("unified-db-restore-")
        .tempdir_in(&config.root)?;
    let work = temporary.path().to_owned();
    let result_file = config
        .result_file
        .clone()
        .unwrap_or_else(|| work.join("results.json"));
    let result_file = if result_file.is_absolute() {
        result_file
    } else {
        std::env::current_dir()?.join(result_file)
    };
    // Reserve fresh evidence; never replace results from another run.
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&result_file)?
        .sync_all()?;
    let evidence = if config.result_file.is_some() {
        result_file.parent().unwrap_or(Path::new(".")).join(format!(
            "fixture-artifacts-{}",
            work.file_name().unwrap().to_string_lossy()
        ))
    } else {
        work.join("evidence")
    };
    fs::create_dir(&evidence)?;
    let progress = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(evidence.join("progress.jsonl"))?;
    let report = Report {
        format_version: 2,
        profile: if config.full { "linux_reference_10gib" } else { "small_companion" }.into(),
        status: "running".into(),
        work_directory: work.display().to_string(),
        evidence_directory: evidence.display().to_string(),
        storage_label: config.storage_label.clone(),
        full_reference: config.full,
        preflight_only: config.preflight_only,
        seed: config.seed,
        payload_bytes_per_row: config.payload_bytes,
        target_rows: config.rows,
        target_logical_bytes: config.logical_bytes(),
        loaded_rows: 0,
        loaded_bytes: 0,
        verified_rows: 0,
        verified_bytes: 0,
        verified_transactions: 0,
        volatile_source_rows: 0,
        volatile_restored_rows: None,
        expected_digest: None,
        actual_digest: None,
        backup_inventory: vec![],
        backup_unchanged: false,
        preflight: None,
        timings: BTreeMap::new(),
        phases: vec![],
        limits: config.limits.clone(),
        error: None,
        claim: "Synthetic functional restore evidence. Small and preflight runs do not pass the 10 GiB gate; no SSD, power-loss, RPO/RTO or full A11 certification is inferred.".into(),
    };
    let _cleanup = if config.preserve {
        let _ = temporary.keep();
        None
    } else {
        Some(temporary)
    };
    let mut runner = Runner {
        config,
        report,
        started: Instant::now(),
        work,
        evidence,
        result_file,
        progress,
        report_sequence: 0,
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runner.run())) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            runner.report.status = "failed".into();
            runner.report.error = Some(error.to_string());
        }
        Err(_) => {
            runner.report.status = "failed".into();
            runner.report.error = Some("unexpected fixture panic; inspect test output".into());
        }
    }
    runner.report.timings.insert(
        "total_seconds".into(),
        runner.started.elapsed().as_secs_f64(),
    );
    runner.phase("finished")?;
    println!(
        "fixture result: status={} path={} work={}",
        runner.report.status,
        runner.result_file.display(),
        runner.work.display()
    );
    let failure = runner.report.error.clone();
    let report = runner.report;
    if let Some(error) = failure {
        return Err(format!(
            "{error}; fixture evidence: {}",
            runner.result_file.display()
        )
        .into());
    }
    Ok(report)
}
impl Runner {
    fn phase(&mut self, name: &str) -> Result<()> {
        let (rss_bytes, peak_rss_bytes) = process_memory();
        let event = Progress {
            phase: name.into(),
            elapsed_seconds: self.started.elapsed().as_secs_f64(),
            loaded_rows: self.report.loaded_rows,
            verified_rows: self.report.verified_rows,
            rss_bytes,
            peak_rss_bytes,
        };
        serde_json::to_writer(&mut self.progress, &event)?;
        self.progress.write_all(b"\n")?;
        self.progress.sync_all()?;
        eprintln!(
            "fixture phase={name} loaded={}/{} verified={}/{} elapsed={:.3}s",
            event.loaded_rows,
            self.config.rows,
            event.verified_rows,
            self.config.rows,
            event.elapsed_seconds
        );
        self.report.phases.push(event);
        self.report_sequence += 1;
        let temporary = self.result_file.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            self.report_sequence
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        serde_json::to_writer_pretty(&mut file, &self.report)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(temporary, &self.result_file)?;
        if let Some(parent) = self.result_file.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
    fn run(&mut self) -> Result<()> {
        self.phase("preflight")?;
        let preflight = inspect_resources(&self.config)?;
        let failures = preflight.failures.clone();
        self.report.preflight = Some(preflight);
        self.phase("preflight_measured")?;
        ensure(failures.is_empty(), &failures.join("; "))?;
        if self.config.preflight_only {
            self.report.status = "preflight_passed".into();
            return Ok(());
        }
        let source = self.work.join("source");
        let archive = self.work.join("backup-archive");
        let destination = self.work.join("isolated-restore");
        let db = Database::open(&source, KEY)?.with_limits(self.config.limits.clone());
        let session = db.admin_session("large-fixture");
        let mut setup = db.begin(&session)?;
        setup.create_table(bulk_table("bulk", StoragePolicy::Durable))?;
        setup.create_table(bulk_table("volatile_fixture", StoragePolicy::MemoryOnly))?;
        setup.commit("schema")?;
        let reader = db.begin(&session)?;
        let bulk_descriptor = reader.table("bulk")?;
        let volatile_descriptor = reader.table("volatile_fixture")?;
        reader.rollback()?;
        self.phase("loading")?;
        let before = Instant::now();
        let mut expected = Vec::with_capacity(self.config.rows);
        let mut manifest =
            BufWriter::new(File::create(self.evidence.join("expected-records.tsv"))?);
        writeln!(manifest, "row_index\tpayload_bytes\trecord_sha256")?;
        for start in (0..self.config.rows).step_by(self.config.chunk_rows) {
            let end = (start + self.config.chunk_rows).min(self.config.rows);
            let mut tx = db.begin(&session)?;
            let mut checks = vec![];
            for index in start..end {
                let payload = payload_for(index, self.config.payload_bytes, self.config.seed);
                checks.push(RowCheck {
                    index,
                    bytes: payload.len(),
                    digest: record_digest(index, payload.as_bytes()),
                });
                tx.insert(
                    "bulk",
                    Row::from([
                        ("id".into(), Value::Text(row_id(index))),
                        ("payload".into(), Value::Text(payload)),
                    ]),
                )?;
            }
            tx.commit(format!("load-{start}"))?;
            for check in checks {
                writeln!(
                    manifest,
                    "{}\t{}\t{}",
                    check.index,
                    check.bytes,
                    hex(&check.digest)
                )?;
                self.report.loaded_rows += 1;
                self.report.loaded_bytes += check.bytes as u64;
                expected.push(check);
            }
            manifest.flush()?;
            self.phase("load_chunk_committed")?;
        }
        manifest.get_ref().sync_all()?;
        self.report.expected_digest = Some(sequence_digest(&expected));
        ensure(
            self.report.loaded_bytes == self.config.logical_bytes(),
            "loaded logical payload differs from target",
        )?;
        let mut volatile = db.begin(&session)?;
        for index in 0..VOLATILE_ROWS {
            volatile.insert(
                "volatile_fixture",
                Row::from([
                    ("id".into(), Value::Text(format!("volatile-canary-{index}"))),
                    (
                        "payload".into(),
                        Value::Text(format!(
                            "VOLATILE_RESTORE_CANARY_{index}_{}",
                            payload_for(index, 4096, self.config.seed)
                        )),
                    ),
                ]),
            )?;
        }
        volatile.commit("volatile-payload")?;
        self.report.volatile_source_rows = VOLATILE_ROWS;
        ensure(
            db.status(&session)?.records == self.config.rows + VOLATILE_ROWS,
            "source canonical record count differs",
        )?;
        db.check_integrity()?;
        self.report.timings.insert(
            "load_and_source_check_seconds".into(),
            before.elapsed().as_secs_f64(),
        );
        self.phase("backup")?;
        let before = Instant::now();
        db.backup(&session, &archive)?;
        self.report
            .timings
            .insert("backup_seconds".into(), before.elapsed().as_secs_f64());
        drop(session);
        drop(db);
        self.phase("backup_inventory")?;
        self.report.backup_inventory = inventory(&archive)?;
        fs::write(
            self.evidence.join("backup-inventory.json"),
            serde_json::to_vec_pretty(&self.report.backup_inventory)?,
        )?;
        self.phase("copy_to_isolated_restore")?;
        let before = Instant::now();
        copy_archive(&archive, &destination, &self.report.backup_inventory)?;
        self.report.timings.insert(
            "restore_copy_seconds".into(),
            before.elapsed().as_secs_f64(),
        );
        self.phase("restore_open")?;
        let before = Instant::now();
        let restored = Database::open(&destination, KEY)?.with_limits(self.config.limits.clone());
        self.report.timings.insert(
            "restore_open_seconds".into(),
            before.elapsed().as_secs_f64(),
        );
        let session = restored.admin_session("large-fixture");
        restored.check_integrity()?;
        let status = restored.status(&session)?;
        ensure(
            status.records == self.config.rows,
            "restored canonical count differs from durable-only count",
        )?;
        ensure(status.tables == 2, "restored catalog count differs")?;
        let mut metadata = restored.begin(&session)?;
        ensure(
            metadata.table("bulk")? == bulk_descriptor,
            "bulk descriptor changed",
        )?;
        ensure(
            metadata.table("volatile_fixture")? == volatile_descriptor,
            "volatile descriptor changed",
        )?;
        let count = metadata.scan("volatile_fixture")?.rows.len();
        self.report.volatile_restored_rows = Some(count);
        ensure(count == 0, "volatile payload survived restore")?;
        metadata.rollback()?;
        self.phase("verify")?;
        let before = Instant::now();
        let mut actual = Vec::with_capacity(expected.len());
        for chunk in expected.chunks(self.config.verify_chunk_rows) {
            // Release each lease before logs/pauses; a full byte pass can exceed 60 seconds.
            let mut reader = restored.begin(&session)?;
            for check in chunk {
                let row = reader
                    .get("bulk", &vec![Value::Text(row_id(check.index))])?
                    .ok_or("restored row missing")?;
                let datum = row
                    .fields
                    .get("payload")
                    .ok_or("restored payload missing")?;
                let Value::Text(payload) = datum.value() else {
                    return Err("restored payload type changed".into());
                };
                ensure(
                    payload.len() == check.bytes,
                    "restored payload length changed",
                )?;
                let generated =
                    payload_for(check.index, self.config.payload_bytes, self.config.seed);
                ensure(
                    payload.as_bytes() == generated.as_bytes(),
                    "restored bytes differ from independent generator",
                )?;
                let digest = record_digest(check.index, payload.as_bytes());
                ensure(
                    digest == check.digest,
                    "restored record digest differs from pre-insert manifest",
                )?;
                actual.push(RowCheck {
                    index: check.index,
                    bytes: payload.len(),
                    digest,
                });
                self.report.verified_rows += 1;
                self.report.verified_bytes += payload.len() as u64;
            }
            reader.rollback()?;
            self.report.verified_transactions += 1;
            self.phase("verified_chunk")?;
            if self.config.verify_pause_ms > 0 && self.report.verified_rows < self.config.rows {
                std::thread::sleep(Duration::from_millis(self.config.verify_pause_ms));
            }
        }
        self.report
            .timings
            .insert("verify_seconds".into(), before.elapsed().as_secs_f64());
        self.report.actual_digest = Some(sequence_digest(&actual));
        ensure(
            self.report.expected_digest == self.report.actual_digest,
            "aggregate digest differs",
        )?;
        ensure(
            self.report.verified_rows == self.config.rows
                && self.report.verified_bytes == self.config.logical_bytes(),
            "restored row/byte target differs",
        )?;
        drop(session);
        drop(restored);
        self.phase("check_backup_immutable")?;
        ensure(
            inventory(&archive)? == self.report.backup_inventory,
            "isolated restore changed backup archive",
        )?;
        self.report.backup_unchanged = true;
        self.report.status = "passed".into();
        Ok(())
    }
}
fn ensure(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned().into())
    }
}
fn row_id(index: usize) -> String {
    format!("row-{index:08}")
}
fn bulk_table(name: &str, storage: StoragePolicy) -> Table {
    Table::new(
        name,
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "payload".into(),
                data_type: DataType::Text,
                nullable: false,
            },
        ],
        vec!["id".into()],
        storage,
    )
}
fn payload_for(index: usize, length: usize, seed: u64) -> String {
    const ALPHABET: &[u8; 64] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_-";
    let mut bytes = vec![0; length];
    let mut random = crate::Seeded::new(seed ^ (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    for chunk in bytes.chunks_mut(8) {
        for (byte, random) in chunk.iter_mut().zip(random.next_u64().to_le_bytes()) {
            *byte = ALPHABET[(random & 63) as usize];
        }
    }
    let marker = format!("fixture-v2-{seed:016x}-row-{index:08}-");
    let count = marker.len().min(bytes.len());
    bytes[..count].copy_from_slice(&marker.as_bytes()[..count]);
    String::from_utf8(bytes).expect("ASCII fixture alphabet")
}
fn record_digest(index: usize, payload: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update((index as u64).to_be_bytes());
    h.update((payload.len() as u64).to_be_bytes());
    h.update(payload);
    h.finalize().into()
}
fn sequence_digest(records: &[RowCheck]) -> String {
    let mut h = Sha256::new();
    for r in records {
        h.update((r.index as u64).to_be_bytes());
        h.update((r.bytes as u64).to_be_bytes());
        h.update(r.digest);
    }
    hex(&h.finalize())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn file_digest(path: &Path) -> Result<String> {
    let mut input = File::open(path)?;
    let mut h = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        h.update(&buffer[..n]);
    }
    Ok(hex(&h.finalize()))
}
fn inventory(root: &Path) -> Result<Vec<FileCheck>> {
    fn walk(root: &Path, path: &Path, out: &mut Vec<FileCheck>) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let e = entry?;
            let kind = e.file_type()?;
            if kind.is_symlink() {
                return Err("backup contains symlink".into());
            }
            if kind.is_dir() {
                walk(root, &e.path(), out)?;
            } else if kind.is_file() {
                out.push(FileCheck {
                    path: e.path().strip_prefix(root)?.to_string_lossy().into_owned(),
                    bytes: e.metadata()?.len(),
                    sha256: file_digest(&e.path())?,
                });
            } else {
                return Err("unsupported backup file type".into());
            }
        }
        Ok(())
    }
    let mut out = vec![];
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}
fn copy_archive(source: &Path, destination: &Path, expected: &[FileCheck]) -> Result<()> {
    fs::create_dir(destination)?;
    let mut dirs = BTreeSet::from([destination.to_owned()]);
    for file in expected {
        let relative = Path::new(&file.path);
        ensure(
            relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
            "unsafe backup relative path",
        )?;
        let out = destination.join(relative);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
            dirs.insert(parent.to_owned());
        }
        fs::copy(source.join(relative), &out)?;
        File::open(out)?.sync_all()?;
    }
    for dir in dirs.iter().rev() {
        File::open(dir)?.sync_all()?;
    }
    ensure(
        inventory(destination)? == expected,
        "restore copy differs from backup checksums",
    )
}

fn inspect_resources(config: &Config) -> Result<Preflight> {
    let (host_memory_bytes, host_available_bytes, memory_measurement) = host_memory();
    let constraints = cgroup_constraints();
    // A sandbox may deny physical-memory sysctl. Available pages still establish
    // a conservative lower bound for a small development run, never the full gate.
    let measured_capacity = host_memory_bytes.or(if config.full {
        None
    } else {
        host_available_bytes
    });
    let (capacity, available) = bound_memory(measured_capacity, host_available_bytes, &constraints);
    let (disk_available_bytes, df) = disk_available(&config.root)?;
    let (required_capacity_bytes, required_available_bytes, required_disk_bytes) = if config.full {
        // MemTotal excludes kernel reservation; allow a documented 4 GiB reserve
        // on a nominal 64 GiB host while preserving 44 GiB free headroom.
        (60 * GIB, 44 * GIB, 60 * GIB)
    } else {
        (
            (config.logical_bytes() * 6 + 64 * 1024 * 1024).max(256 * 1024 * 1024),
            (config.logical_bytes() * 4 + 64 * 1024 * 1024).max(128 * 1024 * 1024),
            config.logical_bytes() * 4 + 64 * 1024 * 1024,
        )
    };
    let mut failures = vec![];
    if config.full {
        if std::env::consts::OS != "linux" {
            failures.push("full reference requires Linux".into());
        }
        if std::env::consts::ARCH != "x86_64" {
            failures.push("full reference requires x86_64".into());
        }
        if cfg!(debug_assertions) {
            failures.push("full reference requires a release build".into());
        }
        if config.logical_bytes() != 10 * GIB {
            failures.push("full reference must contain exactly 10 GiB logical payload".into());
        }
    }
    failures.extend(memory_failures(
        capacity,
        available,
        required_capacity_bytes,
        required_available_bytes,
    ));
    if constraints.iter().any(|c| c.current_bytes.is_none()) {
        failures.push("cgroup memory limit exists but current usage is unavailable".into());
    }
    if disk_available_bytes < required_disk_bytes {
        failures.push(format!(
            "free work disk {disk_available_bytes} below required {required_disk_bytes}"
        ));
    }
    Ok(Preflight {
        os: std::env::consts::OS.into(),
        architecture: std::env::consts::ARCH.into(),
        release_build: !cfg!(debug_assertions),
        host_memory_bytes,
        host_available_bytes,
        memory_measurement,
        cgroup_constraints: constraints,
        effective_capacity_bytes: capacity,
        capacity_is_lower_bound: host_memory_bytes.is_none() && !config.full,
        effective_available_bytes: available,
        required_capacity_bytes,
        required_available_bytes,
        disk_available_bytes,
        required_disk_bytes,
        df,
        failures,
    })
}
fn bound_memory(
    mut capacity: Option<u64>,
    mut available: Option<u64>,
    constraints: &[MemoryConstraint],
) -> (Option<u64>, Option<u64>) {
    for constraint in constraints {
        capacity = Some(capacity.unwrap_or(u64::MAX).min(constraint.capacity_bytes));
        if let Some(current) = constraint.current_bytes {
            available = Some(
                available
                    .unwrap_or(u64::MAX)
                    .min(constraint.capacity_bytes.saturating_sub(current)),
            );
        }
    }
    (capacity, available)
}
fn memory_failures(
    capacity: Option<u64>,
    available: Option<u64>,
    required_capacity: u64,
    required_available: u64,
) -> Vec<String> {
    let mut failures = vec![];
    if capacity.is_none_or(|value| value < required_capacity) {
        failures.push(format!(
            "effective RAM capacity {capacity:?} below required {required_capacity}"
        ));
    }
    if available.is_none_or(|value| value < required_available) {
        failures.push(format!(
            "effective available RAM {available:?} below required {required_available}"
        ));
    }
    failures
}
fn proc_value(text: &str, field: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        line.strip_prefix(field)?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    })
}
fn host_memory() -> (Option<u64>, Option<u64>, String) {
    if let Ok(text) = fs::read_to_string("/proc/meminfo") {
        return (
            proc_value(&text, "MemTotal:"),
            proc_value(&text, "MemAvailable:"),
            "/proc/meminfo; cgroup headroom is bounded separately".into(),
        );
    }
    let total = Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .filter(|v| v.status.success())
        .and_then(|v| String::from_utf8(v.stdout).ok()?.trim().parse().ok());
    let available = Command::new("vm_stat")
        .output()
        .ok()
        .filter(|v| v.status.success())
        .and_then(|v| {
            let text = String::from_utf8(v.stdout).ok()?;
            let page = text
                .lines()
                .next()?
                .split("page size of ")
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?;
            let pages = ["Pages free:", "Pages inactive:", "Pages speculative:"]
                .iter()
                .try_fold(0u64, |sum, field| {
                    let count = text
                        .lines()
                        .find(|line| line.starts_with(field))?
                        .split(':')
                        .nth(1)?
                        .trim()
                        .trim_end_matches('.')
                        .parse::<u64>()
                        .ok()?;
                    sum.checked_add(count)
                })?;
            pages.checked_mul(page)
        });
    (total,available,"macOS physical RAM; available estimate = free+inactive+speculative pages, development only".into())
}
fn cgroup_constraints() -> Vec<MemoryConstraint> {
    let mut paths = BTreeSet::from([
        PathBuf::from("/sys/fs/cgroup"),
        PathBuf::from("/sys/fs/cgroup/memory"),
    ]);
    if let Ok(text) = fs::read_to_string("/proc/self/cgroup") {
        for line in text.lines() {
            let parts = line.splitn(3, ':').collect::<Vec<_>>();
            if parts.len() != 3 {
                continue;
            }
            let base = if parts[1].is_empty() {
                Path::new("/sys/fs/cgroup")
            } else if parts[1].split(',').any(|v| v == "memory") {
                Path::new("/sys/fs/cgroup/memory")
            } else {
                continue;
            };
            let relative = Path::new(parts[2].trim_start_matches('/'));
            if !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
            {
                continue;
            }
            let current = base.join(relative);
            for ancestor in current.ancestors().take_while(|p| p.starts_with(base)) {
                paths.insert(ancestor.to_owned());
            }
        }
    }
    paths
        .into_iter()
        .filter_map(|path| {
            for (limit, usage) in [
                ("memory.max", "memory.current"),
                ("memory.limit_in_bytes", "memory.usage_in_bytes"),
            ] {
                if let Some(capacity_bytes) = fs::read_to_string(path.join(limit))
                    .ok()
                    .and_then(|v| v.trim().parse().ok())
                {
                    return Some(MemoryConstraint {
                        path: path.display().to_string(),
                        capacity_bytes,
                        current_bytes: fs::read_to_string(path.join(usage))
                            .ok()
                            .and_then(|v| v.trim().parse().ok()),
                    });
                }
            }
            None
        })
        .collect()
}
fn disk_available(path: &Path) -> Result<(u64, String)> {
    let output = Command::new("df")
        .arg("-Pk")
        .arg(fs::canonicalize(path)?)
        .output()?;
    ensure(output.status.success(), "df resource preflight failed")?;
    let text = String::from_utf8(output.stdout)?;
    let bytes = text
        .lines()
        .skip(1)
        .find_map(|line| line.split_whitespace().nth(3)?.parse::<u64>().ok())
        .and_then(|v| v.checked_mul(1024))
        .ok_or("cannot parse df available blocks")?;
    Ok((bytes, text))
}
fn process_memory() -> (Option<u64>, Option<u64>) {
    if let Ok(text) = fs::read_to_string("/proc/self/status") {
        return (proc_value(&text, "VmRSS:"), proc_value(&text, "VmHWM:"));
    }
    let rss = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()
        .filter(|v| v.status.success())
        .and_then(|v| {
            String::from_utf8(v.stdout)
                .ok()?
                .trim()
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        });
    (rss, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn payloads_and_hashes_detect_row_swaps_and_mutation() {
        let a = payload_for(0, 257, SEED);
        let b = payload_for(1, 257, SEED);
        assert_eq!(a, payload_for(0, 257, SEED));
        assert_ne!(a, b);
        assert_ne!(
            record_digest(0, a.as_bytes()),
            record_digest(1, a.as_bytes())
        );
        let mut changed = a.into_bytes();
        changed[200] ^= 1;
        assert_ne!(
            record_digest(0, &changed),
            record_digest(0, payload_for(0, 257, SEED).as_bytes())
        );
    }
    #[test]
    fn file_inventory_detects_corruption_without_database_decoder() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("archive");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("data"), b"abcdef").unwrap();
        let expected = inventory(&source).unwrap();
        let restored = root.path().join("restore");
        copy_archive(&source, &restored, &expected).unwrap();
        fs::write(restored.join("data"), b"abcdeg").unwrap();
        assert_ne!(inventory(&restored).unwrap(), expected);
        assert_eq!(inventory(&source).unwrap(), expected);
    }
    #[test]
    fn proc_memory_parser_preserves_units_and_missing_values() {
        assert_eq!(
            proc_value("MemTotal: 1234 kB\nMemAvailable: 456 kB\n", "MemTotal:"),
            Some(1234 * 1024)
        );
        assert_eq!(proc_value("MemTotal: 1234 kB\n", "MemAvailable:"), None);
    }

    #[test]
    fn nominal_64gib_class_allows_kernel_reservation_and_clamps_cgroups() {
        let required_capacity = 60 * GIB;
        let required_available = 44 * GIB;
        let (capacity, available) = bound_memory(Some(63 * GIB), Some(45 * GIB), &[]);
        assert!(
            memory_failures(capacity, available, required_capacity, required_available).is_empty()
        );
        assert!(
            !memory_failures(
                Some(59 * GIB),
                Some(45 * GIB),
                required_capacity,
                required_available
            )
            .is_empty()
        );
        let limited = MemoryConstraint {
            path: "test-cgroup".into(),
            capacity_bytes: 3 * GIB,
            current_bytes: Some(GIB),
        };
        let (capacity, available) = bound_memory(Some(63 * GIB), Some(45 * GIB), &[limited]);
        assert_eq!(capacity, Some(3 * GIB));
        assert_eq!(available, Some(2 * GIB));
        assert_eq!(
            memory_failures(capacity, available, required_capacity, required_available).len(),
            2
        );
    }

    #[test]
    fn failed_full_preflight_preserves_all_blockers_without_loading_data() {
        let root = tempfile::tempdir().unwrap();
        let result = root.path().join("failed-preflight.json");
        let mut config = Config::small(root.path().into());
        config.full = true;
        config.preflight_only = true;
        config.preserve = true;
        config.result_file = Some(result.clone());
        // A smaller target cannot masquerade as the full fixture, even on a
        // host where every platform/resource requirement is satisfied.
        assert!(execute(config).is_err());
        let report: serde_json::Value =
            serde_json::from_reader(File::open(result).unwrap()).unwrap();
        assert_eq!(report["status"], "failed");
        assert_eq!(report["loaded_bytes"], 0);
        assert_eq!(report["verified_bytes"], 0);
        assert_eq!(report["preflight"]["required_capacity_bytes"], 60 * GIB);
        assert_eq!(report["preflight"]["required_available_bytes"], 44 * GIB);
        assert_eq!(report["preflight"]["required_disk_bytes"], 60 * GIB);
        assert!(
            report["preflight"]["failures"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error.as_str().unwrap().contains("exactly 10 GiB"))
        );
        let work = Path::new(report["work_directory"].as_str().unwrap());
        assert!(!work.join("source").exists());
        assert!(
            Path::new(report["evidence_directory"].as_str().unwrap())
                .join("progress.jsonl")
                .is_file()
        );
    }

    #[test]
    fn existing_evidence_file_is_not_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let result = root.path().join("prior.json");
        fs::write(&result, b"previous evidence").unwrap();
        let mut config = Config::small(root.path().into());
        config.result_file = Some(result.clone());
        assert!(execute(config).is_err());
        assert_eq!(fs::read(result).unwrap(), b"previous evidence");
    }
}
