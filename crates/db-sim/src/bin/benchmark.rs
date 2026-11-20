//! Reproducible synthetic evidence, with no performance or capacity promises.
use db_core::{
    AccessPolicy, Column, DataType, Database, EdgeType, Error, IndexState, JsonPathIndex, Limits,
    Row, SearchIndex, Session, StoragePolicy, Table, Value,
};
use db_sim::Seeded;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    error::Error as StdError,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const PROFILES: [&str; 5] = ["kv", "sql", "search", "graph", "mixed"];

struct Options {
    output: PathBuf,
    iterations: usize,
    repeats: usize,
    rows: usize,
    warmup: usize,
    seed: u64,
    profiles: Vec<String>,
    hardware: String,
}

impl Options {
    fn parse() -> Result<Self, Box<dyn StdError>> {
        let mut options = Self {
            output: PathBuf::new(),
            iterations: 100,
            repeats: 3,
            rows: 64,
            warmup: 10,
            seed: 1,
            profiles: PROFILES.iter().map(|s| (*s).into()).collect(),
            hardware: "unspecified storage device".into(),
        };
        let mut args = std::env::args().skip(1);
        while let Some(argument) = args.next() {
            if argument == "--help" {
                println!(
                    "benchmark --output NEW_DIRECTORY [--iterations 100] [--repeats 3] [--rows 64] [--warmup 10] [--seed 1] [--profile all|kv|sql|search|graph|mixed] [--hardware-label TEXT]"
                );
                std::process::exit(0);
            }
            let value = args.next().ok_or("missing option value")?;
            match argument.as_str() {
                "--output" => options.output = value.into(),
                "--iterations" => options.iterations = value.parse()?,
                "--repeats" => options.repeats = value.parse()?,
                "--rows" => options.rows = value.parse()?,
                "--warmup" => options.warmup = value.parse()?,
                "--seed" => options.seed = value.parse()?,
                "--hardware-label" => options.hardware = value,
                "--profile" if value == "all" => {
                    options.profiles = PROFILES.iter().map(|s| (*s).into()).collect();
                }
                "--profile" if PROFILES.contains(&value.as_str()) => options.profiles = vec![value],
                _ => return Err(format!("unknown option or value: {argument}").into()),
            }
        }
        if options.output.as_os_str().is_empty() {
            return Err("--output is required".into());
        }
        if !(1..=1_000_000).contains(&options.iterations)
            || !(3..=20).contains(&options.repeats)
            || !(8..=10_000).contains(&options.rows)
            || options.warmup > 10_000
        {
            return Err(
                "iterations 1..1000000, repeats 3..20, rows 8..10000, warmup 0..10000 required"
                    .into(),
            );
        }
        Ok(options)
    }
}

#[derive(Serialize)]
struct Run {
    profile: String,
    repeat: usize,
    attempted: usize,
    succeeded: usize,
    errors: BTreeMap<String, usize>,
    elapsed_seconds: f64,
    attempted_ops_per_second: f64,
    successful_ops_per_second: f64,
    p50_ns: u64,
    p95_ns: u64,
    p99_ns: u64,
    wal_bytes_before: u64,
    wal_bytes_after: u64,
    database_bytes_after: u64,
}

fn command(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn key(index: usize) -> Vec<Value> {
    vec![Value::Text(format!("p{index:06}"))]
}

fn product(index: usize, gsm: i64) -> Row {
    Row::from([
        ("id".into(), Value::Text(format!("p{index:06}"))),
        ("supplier".into(), Value::Text(format!("s{}", index % 8))),
        (
            "title".into(),
            Value::Text(
                if index.is_multiple_of(2) {
                    "cotton fabric"
                } else {
                    "polyester fabric"
                }
                .into(),
            ),
        ),
        (
            "attributes".into(),
            Value::Json(
                serde_json::json!({"gsm":gsm,"material":if index.is_multiple_of(2){"Cotton"}else{"Polyester"}}),
            ),
        ),
    ])
}

fn edge(index: usize) -> Row {
    Row::from([
        ("id".into(), Value::Text(format!("e{index:06}"))),
        ("supplier".into(), Value::Text(format!("s{}", index % 8))),
        ("product".into(), Value::Text(format!("p{index:06}"))),
    ])
}

fn text_column(name: &str) -> Column {
    Column {
        name: name.into(),
        data_type: DataType::Text,
        nullable: false,
    }
}

fn fixture(path: &Path, rows: usize, limits: &Limits) -> Result<(Database, Session), Error> {
    // A known fixture key is intentionally confined to new synthetic databases.
    let db = Database::open(path, [0xb7; 32])?.with_limits(limits.clone());
    let admin = db.admin_session("benchmark");
    let mut tx = db.begin(&admin)?;
    tx.create_table(Table::new(
        "suppliers",
        vec![text_column("id"), text_column("name")],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))?;
    tx.create_table(Table::new(
        "products",
        vec![
            text_column("id"),
            text_column("supplier"),
            text_column("title"),
            Column {
                name: "attributes".into(),
                data_type: DataType::Json { schema: None },
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))?;
    tx.create_json_index(
        "products",
        JsonPathIndex {
            name: "gsm".into(),
            field: "attributes".into(),
            path: "$.gsm".into(),
            data_type: DataType::Int,
            state: IndexState::Ready,
        },
    )?;
    tx.create_search_index(
        "products",
        SearchIndex::new("text", [("title".into(), 1.0)]),
    )?;
    let mut edges = Table::new(
        "supplies",
        ["id", "supplier", "product"]
            .into_iter()
            .map(text_column)
            .collect(),
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    edges.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "suppliers".into(),
        to_table: "products".into(),
        from_columns: vec!["supplier".into()],
        to_columns: vec!["product".into()],
    });
    tx.create_table(edges)?;
    tx.create_table(Table::new(
        "outbox",
        vec![text_column("id"), text_column("product")],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))?;
    for index in 0..8 {
        tx.insert(
            "suppliers",
            Row::from([
                ("id".into(), Value::Text(format!("s{index}"))),
                ("name".into(), Value::Text(format!("Supplier {index}"))),
            ]),
        )?;
    }
    for index in 0..rows {
        tx.insert("products", product(index, 180 + (index % 100) as i64))?;
        tx.insert("supplies", edge(index))?;
    }
    for table in ["products", "suppliers", "supplies", "outbox"] {
        tx.grant(
            "bench-client",
            "benchmark",
            table,
            AccessPolicy {
                read: true,
                write: true,
                ..AccessPolicy::default()
            },
        )?;
    }
    tx.commit("fixture")?;
    db.check_integrity()?;
    let session = db.session("bench-client", "benchmark");
    Ok((db, session))
}

fn exercise(
    profile: &str,
    db: &Database,
    session: &Session,
    index: usize,
    iteration: usize,
) -> Result<(), Error> {
    let mut tx = db.begin(session)?;
    match profile {
        "kv" => {
            if iteration.is_multiple_of(5) {
                tx.put("products", product(index, 180 + (index % 100) as i64))?;
                tx.commit(format!("kv-{iteration}"))?;
            } else {
                if tx.get("products", &key(index))?.is_none() {
                    return Err(Error::Corruption);
                }
                tx.rollback()?;
            }
        }
        "sql" => {
            let result = db_sql::execute(
                &mut tx,
                "SELECT p.id, p.title, s.name FROM products p JOIN suppliers s ON p.supplier = s.id WHERE p.id = $1 AND JSON_VALUE(p.attributes, '$.gsm') >= 180",
                &[Value::Text(format!("p{index:06}"))],
            )?;
            if result.rows.len() != 1 {
                return Err(Error::Corruption);
            }
            tx.rollback()?;
        }
        "search" => {
            if tx
                .search("products", "text", "cotton OR polyester", 20)?
                .hits
                .is_empty()
            {
                return Err(Error::Corruption);
            }
            tx.rollback()?;
        }
        "graph" => {
            if tx
                .traverse(
                    "supplies",
                    &vec![Value::Text(format!("s{}", index % 8))],
                    1,
                    false,
                )?
                .rows
                .is_empty()
            {
                return Err(Error::Corruption);
            }
            tx.rollback()?;
        }
        "mixed" => {
            tx.put("products", product(index, 220))?;
            tx.put("supplies", edge(index))?;
            tx.insert(
                "outbox",
                Row::from([
                    ("id".into(), Value::Text(format!("event-{iteration}"))),
                    ("product".into(), Value::Text(format!("p{index:06}"))),
                ]),
            )?;
            if tx
                .lookup_index("products", "gsm", &vec![Value::Int(220)])?
                .rows
                .is_empty()
                || tx.search("products", "text", "fabric", 20)?.hits.is_empty()
                || tx
                    .traverse(
                        "supplies",
                        &vec![Value::Text(format!("s{}", index % 8))],
                        1,
                        false,
                    )?
                    .rows
                    .is_empty()
            {
                return Err(Error::Corruption);
            }
            tx.commit(format!("mixed-{iteration}"))?;
        }
        _ => return Err(Error::Unsupported("benchmark profile".into())),
    }
    Ok(())
}

fn sizes(path: &Path) -> std::io::Result<(u64, u64)> {
    let mut wal = 0;
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            let (w, t) = sizes(&entry.path())?;
            wal += w;
            total += t;
        } else {
            total += metadata.len();
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "log")
            {
                wal += metadata.len();
            }
        }
    }
    Ok((wal, total))
}

fn percentile(sorted: &[u64], percent: usize) -> u64 {
    sorted[(sorted.len() * percent).div_ceil(100).max(1) - 1]
}

fn main() -> Result<(), Box<dyn StdError>> {
    let options = Options::parse()?;
    fs::create_dir(&options.output)?;
    let raw = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(options.output.join("latencies.csv"))?;
    let mut csv = BufWriter::new(raw);
    writeln!(csv, "profile,repeat,iteration,latency_ns,outcome")?;
    let limits = Limits::default();
    let mut runs = Vec::new();
    for profile in &options.profiles {
        for repeat in 0..options.repeats {
            let path = options.output.join(format!("database-{profile}-{repeat}"));
            let (db, session) = fixture(&path, options.rows, &limits)?;
            let mut random = Seeded::new(options.seed);
            for iteration in 0..options.warmup {
                exercise(
                    profile,
                    &db,
                    &session,
                    random.choose(options.rows),
                    iteration,
                )?;
            }
            let (wal_bytes_before, _) = sizes(&path)?;
            let mut latencies = Vec::with_capacity(options.iterations);
            let mut errors = BTreeMap::new();
            let mut succeeded = 0;
            let started = Instant::now();
            for iteration in 0..options.iterations {
                let index = random.choose(options.rows);
                let before = Instant::now();
                let outcome = exercise(profile, &db, &session, index, iteration + options.warmup);
                let latency = u64::try_from(before.elapsed().as_nanos()).unwrap_or(u64::MAX);
                latencies.push(latency);
                let outcome = match outcome {
                    Ok(()) => {
                        succeeded += 1;
                        "ok".to_owned()
                    }
                    Err(error) => {
                        let category = error.to_string().replace([',', '\n', '\r'], " ");
                        *errors.entry(category.clone()).or_insert(0) += 1;
                        category
                    }
                };
                writeln!(csv, "{profile},{repeat},{iteration},{latency},{outcome}")?;
            }
            let elapsed_seconds = started.elapsed().as_secs_f64();
            latencies.sort_unstable();
            let (wal_bytes_after, database_bytes_after) = sizes(&path)?;
            runs.push(Run {
                profile: profile.clone(),
                repeat,
                attempted: options.iterations,
                succeeded,
                errors,
                elapsed_seconds,
                attempted_ops_per_second: options.iterations as f64 / elapsed_seconds,
                successful_ops_per_second: succeeded as f64 / elapsed_seconds,
                p50_ns: percentile(&latencies, 50),
                p95_ns: percentile(&latencies, 95),
                p99_ns: percentile(&latencies, 99),
                wal_bytes_before,
                wal_bytes_after,
                database_bytes_after,
            });
            db.check_integrity()?;
        }
    }
    csv.flush()?;
    csv.get_ref().sync_all()?;
    let cpu = command("sysctl", &["-n", "machdep.cpu.brand_string"]).or_else(|| {
        fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("model name\t:")
                    .map(str::trim)
                    .map(str::to_owned)
            })
        })
    });
    let report = serde_json::json!({
        "experimental":true,"unix_time":SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        "fixture":{"rows":options.rows,"suppliers":8,"edges":options.rows,"seed":options.seed,"warmup_operations":options.warmup,"measured_operations_per_repeat":options.iterations,"repeats":options.repeats},
        "environment":{"os":std::env::consts::OS,"architecture":std::env::consts::ARCH,"cpu":cpu,"logical_cpus":std::thread::available_parallelism().ok().map(|n|n.get()),"uname":command("uname", &["-a"]),"rustc":command("rustc", &["--version","--verbose"]),"cargo":command("cargo", &["--version"]),"hardware_label":options.hardware,"package_version":env!("CARGO_PKG_VERSION"),"build_profile":if cfg!(debug_assertions){"debug"}else{"release"}},
        "contracts":{"durability":"local encrypted WAL with flush before durable success","isolation":"serializable","security":"non-admin tenant-scoped core session with explicit grants; trusted in-process host","transport":"embedded API, no TLS overhead measured","limits":limits,"fixture_key":"known synthetic fixture key; never use for real data"},
        "profiles":{"kv":"80% point reads, 20% durable puts; full index maintenance","sql":"read-only supplier join plus key and typed JSON predicates","search":"read-only exact authorized BM25, cotton OR polyester, limit 20","graph":"read-only supplier-to-products traversal, one hop","mixed":"durable product+edge+outbox update, JSON index lookup, search and graph in same transaction"},
        "measurement":{"latencies":"all attempts, begin through rollback/commit, in nanoseconds; nearest-rank percentiles","throughput":"wall time includes raw CSV recording and driver overhead","cache":"warm in-process fixtures after explicit warmup; no cold-device claim","amplification":"not measured; retained WAL/data bytes are not physical write amplification","comparability":"synthetic development evidence only, no production SLO or competitive claim"},
        "runs":runs
    });
    let mut summary = File::create(options.output.join("summary.json"))?;
    serde_json::to_writer_pretty(&mut summary, &report)?;
    summary.write_all(b"\n")?;
    summary.sync_all()?;
    println!("{}", options.output.join("summary.json").display());
    if runs.iter().any(|run| !run.errors.is_empty()) {
        return Err("benchmark recorded operation failures; inspect summary and raw CSV".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn percentile_uses_nearest_rank() {
        let values: Vec<_> = (1..=100).collect();
        assert_eq!(percentile(&values, 50), 50);
        assert_eq!(percentile(&values, 95), 95);
        assert_eq!(percentile(&values, 99), 99);
        assert_eq!(percentile(&[7], 99), 7);
    }
}
