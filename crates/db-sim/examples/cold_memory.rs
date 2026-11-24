//! Resident memory of an opened database, with and without a run checkpoint.
//!
//! `cargo run --release --locked -p db-sim --example cold_memory -- load <dir> <rows> <checkpoint:0|1>`
//! then `... -- open <dir>` in a fresh process. The open prints its resident set size; with
//! a checkpoint the durable rows are read from the run, not held in memory.
//! `... -- churn <dir> <rounds> <rows>` updates random rows and checkpoints each round,
//! printing bytes written per checkpoint.
//! Development evidence only; macOS and Linux (`ps` reports the resident set).
use db_core::{Column, DataType, Database, Row, StoragePolicy, Table, Value};
use std::error::Error;

const KEY: [u8; 32] = [61; 32];

fn rss_kib() -> u64 {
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
    let args: Vec<String> = std::env::args().collect();
    let directory = std::path::Path::new(&args[2]);
    match args[1].as_str() {
        "load" => {
            let rows: i64 = args[3].parse()?;
            let checkpoint = args[4] == "1";
            let db = Database::open(directory, KEY)?.with_limits(db_core::Limits {
                instance_bytes: 8 << 30,
                ..Default::default()
            });
            let session = db.admin_session("probe");
            let mut tx = db.begin(&session)?;
            tx.create_table(Table::new(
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
            ))?;
            tx.commit("schema")?;
            for chunk in 0..(rows + 999) / 1000 {
                let mut tx = db.begin(&session)?;
                for id in chunk * 1000..((chunk + 1) * 1000).min(rows) {
                    tx.put(
                        "items",
                        Row::from([
                            ("id".into(), Value::Int(id)),
                            (
                                "body".into(),
                                Value::Text(format!("{id:08}-{}", "x".repeat(400))),
                            ),
                        ]),
                    )?;
                }
                tx.commit(format!("load-{chunk}"))?;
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
            let db = Database::open(directory, KEY)?.with_limits(db_core::Limits {
                instance_bytes: 8 << 30,
                ..Default::default()
            });
            let opened = started.elapsed();
            let mut tx = db.begin(&db.admin_session("probe"))?;
            let found = tx.get("items", &vec![Value::Int(12_345)])?.is_some();
            println!(
                "opened in {:.2}s, rss_kib {}, row 12345 found {found}",
                opened.as_secs_f64(),
                rss_kib()
            );
        }
        "churn" => {
            // Rounds of small updates, each followed by a checkpoint: bytes written to new
            // files under `runs/` (runs and snapshots) and the checkpoint's time.
            let (rounds, per_round): (u64, i64) = (args[3].parse()?, args[4].parse()?);
            let db = Database::open(directory, KEY)?.with_limits(db_core::Limits {
                instance_bytes: 8 << 30,
                ..Default::default()
            });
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
