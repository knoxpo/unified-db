//! Resident memory of an opened database, with and without a run checkpoint.
//!
//! `cargo run --release --locked -p db-sim --example cold_memory -- load <dir> <rows> <checkpoint:0|1>`
//! then `... -- open <dir> [rows]` in a fresh process. The open prints its resident set size; with
//! a checkpoint the durable rows are read from the run, not held in memory.
//! `... -- churn <dir> <rounds> <rows>` updates random rows and checkpoints each round,
//! printing bytes written per checkpoint.
//! Development evidence only; macOS (`ps` reports the resident set) and Linux (`/proc`, which
//! also gives the peak).
use db_core::{
    Column, DataType, Database, IndexState, OrderedIndex, Row, StoragePolicy, Table, Value,
};
use std::error::Error;

const KEY: [u8; 32] = [61; 32];

/// A field of `/proc/self/status` in KiB (Linux only).
fn status_kib(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(field))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn rss_kib() -> u64 {
    if let Some(kib) = status_kib("VmRSS:") {
        return kib;
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

fn main() -> Result<(), Box<dyn Error>> {
    run()?;
    if let Some(peak) = status_kib("VmHWM:") {
        println!("peak rss_kib {peak}");
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let directory = std::path::Path::new(&args[2]);
    match args[1].as_str() {
        "load" => {
            let rows: i64 = args[3].parse()?;
            let checkpoint = args[4] == "1";
            // `indexed`: a unique, ordered-indexed code column beside the body.
            let indexed = args.get(5).is_some_and(|a| a == "indexed");
            let db = Database::open(directory, KEY)?;
            let session = db.admin_session("probe");
            let mut tx = db.begin(&session)?;
            let mut table = Table::new(
                "items",
                vec![
                    Column {
                        name: "id".into(),
                        data_type: DataType::Int,
                        nullable: false,
                    },
                    Column {
                        name: "body".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    },
                ],
                vec!["id".into()],
                StoragePolicy::Durable,
            );
            if indexed {
                table.columns.push(Column {
                    name: "code".into(),
                    data_type: DataType::Text,
                    nullable: false,
                });
                table.unique.push(vec!["code".into()]);
                table.indexes.push(OrderedIndex {
                    name: "by_code".into(),
                    columns: vec!["code".into()],
                    unique: false,
                    state: IndexState::Ready,
                });
            }
            tx.create_table(table)?;
            tx.commit("schema")?;
            // Bytes of files that appear under runs/ (runs and snapshots), each at the largest
            // size a scan after a commit saw: checkpoints write them in the background, so a
            // file removed between two scans may count short.
            let started = std::time::Instant::now();
            let mut seen = std::collections::BTreeMap::new();
            let mut logged = 0u64;
            // The slowest commit, and how many took over 100 ms: a checkpoint under the
            // commit lock shows here.
            let (mut slowest, mut slow) = (std::time::Duration::ZERO, 0u64);
            let mut wal_before = 0u64;
            for chunk in 0..(rows + 999) / 1000 {
                let mut tx = db.begin(&session)?;
                for id in chunk * 1000..((chunk + 1) * 1000).min(rows) {
                    let mut row = Row::from([
                        ("id".into(), Value::Int(id)),
                        (
                            "body".into(),
                            Value::Text(format!("{id:08}-{}", "x".repeat(400))),
                        ),
                    ]);
                    if indexed {
                        row.insert("code".into(), Value::Text(format!("c{id:010}")));
                    }
                    tx.put("items", row)?;
                }
                let committing = std::time::Instant::now();
                tx.commit(format!("load-{chunk}"))?;
                let took = committing.elapsed();
                slowest = slowest.max(took);
                slow += u64::from(took.as_millis() > 100);
                for entry in std::fs::read_dir(directory.join("runs"))? {
                    let entry = entry?;
                    let len = entry.metadata()?.len();
                    let size = seen.entry(entry.file_name()).or_insert(0);
                    *size = len.max(*size);
                }
                let written: u64 = seen.values().sum();
                let wal: u64 = std::fs::read_dir(directory.join("wal"))?
                    .map(|e| e.and_then(|e| e.metadata()).map(|m| m.len()).unwrap_or(0))
                    .sum();
                if wal < wal_before {
                    logged += wal_before;
                }
                wal_before = wal;
                if (chunk + 1) % 1_000 == 0 {
                    let runs = seen
                        .keys()
                        .filter(|n| n.to_string_lossy().ends_with(".run"))
                        .count();
                    println!(
                        "{} rows: {:.0}s, rss_kib {}, run+snapshot bytes written {} MiB, log about {} MiB, runs created {runs}, slowest commit {} ms, {slow} over 100 ms",
                        (chunk + 1) * 1000,
                        started.elapsed().as_secs_f64(),
                        rss_kib(),
                        written >> 20,
                        (logged + wal) >> 20,
                        slowest.as_millis(),
                    );
                }
            }
            if checkpoint {
                db.checkpoint(&session)?;
            }
            println!(
                "loaded {rows} rows, checkpoint {checkpoint}, rss_kib {}",
                rss_kib()
            );
        }
        "open" => {
            let started = std::time::Instant::now();
            let db = Database::open(directory, KEY)?;
            let opened = started.elapsed();
            let mut tx = db.begin(&db.admin_session("probe"))?;
            let found = tx.get("items", &vec![Value::Int(12_345)])?.is_some();
            println!(
                "opened in {:.2}s, rss_kib {}, row 12345 found {found}",
                opened.as_secs_f64(),
                rss_kib()
            );
            // Random point reads over the whole key space, then the same keys again, then a hot
            // set: 1,000 of them read ten times over, which fits the block cache.
            let rows: u64 = args
                .get(3)
                .map(|n| n.parse())
                .transpose()?
                .unwrap_or(200_000);
            let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
            let keys: Vec<i64> = (0..10_000)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed % rows) as i64
                })
                .collect();
            for pass in ["first", "repeat"] {
                let started = std::time::Instant::now();
                let mut hits = 0;
                for id in &keys {
                    hits += usize::from(tx.get("items", &vec![Value::Int(*id)])?.is_some());
                }
                let elapsed = started.elapsed();
                println!(
                    "{pass} pass: 10000 random gets, {hits} found, {:.1} us each, rss_kib {}",
                    elapsed.as_secs_f64() * 1e6 / 10_000.0,
                    rss_kib()
                );
            }
            let started = std::time::Instant::now();
            let mut hits = 0;
            for id in keys[..1_000].iter().cycle().take(10_000) {
                hits += usize::from(tx.get("items", &vec![Value::Int(*id)])?.is_some());
            }
            println!(
                "hot pass: 10000 gets over 1000 keys, {hits} found, {:.1} us each, rss_kib {}",
                started.elapsed().as_secs_f64() * 1e6 / 10_000.0,
                rss_kib()
            );
            if args.get(4).is_some_and(|a| a == "indexed") {
                let started = std::time::Instant::now();
                let mut hits = 0;
                for id in &keys {
                    let code = vec![Value::Text(format!("c{id:010}"))];
                    hits += tx.lookup_index("items", "by_code", &code)?.rows.len();
                }
                println!(
                    "index pass: 10000 random index lookups, {hits} found, {:.1} us each, rss_kib {}",
                    started.elapsed().as_secs_f64() * 1e6 / 10_000.0,
                    rss_kib()
                );
            }
        }
        "churn" => {
            // Rounds of small updates, each followed by a checkpoint: bytes written to new
            // files under `runs/` (runs and snapshots) and the checkpoint's time.
            let (rounds, per_round): (u64, i64) = (args[3].parse()?, args[4].parse()?);
            let db = Database::open(directory, KEY)?;
            let session = db.admin_session("probe");
            let files = || -> std::collections::BTreeMap<std::ffi::OsString, u64> {
                std::fs::read_dir(directory.join("runs"))
                    .unwrap()
                    .map(|e| {
                        let e = e.unwrap();
                        (e.file_name(), e.metadata().unwrap().len())
                    })
                    .collect()
            };
            let (mut total_bytes, mut total_secs) = (0u64, 0f64);
            let mut seed = 0x2545_f491_u64;
            for round in 0..rounds {
                let mut tx = db.begin(&session)?;
                for _ in 0..per_round {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let id = (seed % 200_000) as i64;
                    tx.put(
                        "items",
                        Row::from([
                            ("id".into(), Value::Int(id)),
                            (
                                "body".into(),
                                Value::Text(format!("{id:08}-{round}-{}", "y".repeat(400))),
                            ),
                        ]),
                    )?;
                }
                tx.commit(format!("churn-{round}"))?;
                let before = files();
                let started = std::time::Instant::now();
                db.checkpoint(&session)?;
                let secs = started.elapsed().as_secs_f64();
                let after = files();
                let written: u64 = after
                    .iter()
                    .filter(|(name, _)| !before.contains_key(*name))
                    .map(|(_, len)| len)
                    .sum();
                let runs = after
                    .keys()
                    .filter(|n| n.to_string_lossy().ends_with(".run"))
                    .count();
                total_bytes += written;
                total_secs += secs;
                println!(
                    "round {round}: wrote {} KiB in {secs:.3}s, runs {runs}",
                    written / 1024
                );
            }
            println!(
                "total: {} MiB written, {total_secs:.2}s in checkpoints, rss_kib {}",
                total_bytes >> 20,
                rss_kib()
            );
        }
        _ => {
            return Err(
                "usage: load <dir> <rows> <0|1> | open <dir> | churn <dir> <rounds> <rows>".into(),
            );
        }
    }
    Ok(())
}
