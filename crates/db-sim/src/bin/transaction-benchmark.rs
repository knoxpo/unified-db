//! Paired-build transaction/query evidence; verification is outside operation timing.
use db_core::{
    AccessPolicy, Column, CommitReceipt, DataType, Database, EdgeType, IndexState, LabeledRow,
    OrderedIndex, Relation, Row, SearchIndex, SearchResults, Session, StoragePolicy, Value,
};
use db_sim::Seeded;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    hint::black_box,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const PROFILES: [&str; 12] = [
    "begin",
    "native_point",
    "sql_point",
    "sql_batch",
    "savepoints",
    "sql_count",
    "sql_join",
    "search",
    "graph",
    "staged_put",
    "durable_put",
    "write_batch",
];

struct Options {
    output: PathBuf,
    rows: Vec<usize>,
    iterations: usize,
    repeats: usize,
    warmup: usize,
    seed: u64,
}

impl Options {
    fn parse() -> Result<Self, Box<dyn Error>> {
        let mut options = Self {
            output: PathBuf::new(),
            rows: vec![64, 256, 1024],
            iterations: 100,
            repeats: 3,
            warmup: 10,
            seed: 20261120,
        };
        let mut args = std::env::args().skip(1);
        while let Some(flag) = args.next() {
            let value = args.next().ok_or("missing option value")?;
            match flag.as_str() {
                "--output" => options.output = value.into(),
                "--rows" => {
                    options.rows = value.split(',').map(str::parse).collect::<Result<_, _>>()?
                }
                "--iterations" => options.iterations = value.parse()?,
                "--repeats" => options.repeats = value.parse()?,
                "--warmup" => options.warmup = value.parse()?,
                "--seed" => options.seed = value.parse()?,
                _ => return Err(format!("unknown option: {flag}").into()),
            }
        }
        if options.output.as_os_str().is_empty()
            || options.rows.is_empty()
            || options.rows.len() > 6
            || options.rows.iter().any(|n| !(8..=4096).contains(n))
            || !(10..=10000).contains(&options.iterations)
            || !(3..=10).contains(&options.repeats)
            || options.warmup > 1000
        {
            return Err("require fresh --output; 1..6 sizes of 8..4096 rows; iterations 10..10000, repeats 3..10, warmup 0..1000".into());
        }
        options.rows.sort_unstable();
        options.rows.dedup();
        Ok(options)
    }
}

fn column(name: &str, data_type: DataType) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable: false,
    }
}

fn document(id: usize, revision: usize) -> Row {
    Row::from([
        ("id".into(), Value::Int(id as i64)),
        ("supplier".into(), Value::Int((id % 8) as i64)),
        ("bucket".into(), Value::Int(((id + revision) % 16) as i64)),
        (
            "title".into(),
            Value::Text(
                if (id + revision).is_multiple_of(2) {
                    "cotton fabric"
                } else {
                    "linen fabric"
                }
                .into(),
            ),
        ),
        ("revision".into(), Value::Int(revision as i64)),
    ])
}

fn fixture(path: &Path, rows: usize) -> Result<(Database, Session), db_core::Error> {
    let db = Database::open(path, [81; 32])?;
    let mut tx = db.begin(&db.admin_session("benchmark"))?;
    tx.create_table(suppliers_table())?;
    tx.create_table(documents_table())?;
    let mut edges = db_core::Table::new(
        "edges",
        vec![
            column("id", DataType::Int),
            column("src", DataType::Int),
            column("dst", DataType::Int),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    edges.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "suppliers".into(),
        to_table: "docs".into(),
        from_columns: vec!["src".into()],
        to_columns: vec!["dst".into()],
    });
    tx.create_table(edges)?;
    for id in 0..8 {
        tx.insert(
            "suppliers",
            Row::from([
                ("id".into(), Value::Int(id)),
                ("name".into(), Value::Text(format!("supplier-{id}"))),
            ]),
        )?;
    }
    for id in 0..rows {
        tx.insert("docs", document(id, 0))?;
        tx.insert(
            "edges",
            Row::from([
                ("id".into(), Value::Int(id as i64)),
                ("src".into(), Value::Int((id % 8) as i64)),
                ("dst".into(), Value::Int(id as i64)),
            ]),
        )?;
    }
    for table in ["docs", "suppliers", "edges"] {
        tx.grant(
            "client",
            "benchmark",
            table,
            AccessPolicy {
                read: true,
                write: true,
                ..Default::default()
            },
        )?;
    }
    tx.commit("fixture")?;
    db.check_integrity()?;
    let session = db.session("client", "benchmark");
    Ok((db, session))
}

fn suppliers_table() -> db_core::Table {
    db_core::Table::new(
        "suppliers",
        vec![column("id", DataType::Int), column("name", DataType::Text)],
        vec!["id".into()],
        StoragePolicy::Durable,
    )
}
fn documents_table() -> db_core::Table {
    let mut table = db_core::Table::new(
        "docs",
        vec![
            column("id", DataType::Int),
            column("supplier", DataType::Int),
            column("bucket", DataType::Int),
            column("title", DataType::Text),
            column("revision", DataType::Int),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    table.indexes.push(OrderedIndex {
        name: "bucket".into(),
        columns: vec!["bucket".into()],
        unique: false,
        state: IndexState::Ready,
    });
    table
        .search
        .push(SearchIndex::new("text", [("title".into(), 1.0)]));
    table
}
enum Observation {
    Empty,
    Points(Vec<Option<LabeledRow>>),
    Sql(Vec<db_sql::QueryResult>),
    Search(SearchResults),
    Graph(Relation),
    Staged(Option<LabeledRow>, Row),
    Receipt(CommitReceipt, Vec<Row>),
}

fn exercise(
    db: &Database,
    session: &Session,
    profile: &str,
    id: usize,
    sequence: usize,
) -> Result<Observation, db_core::Error> {
    let mut tx = db.begin(session)?;
    let key = vec![Value::Int(id as i64)];
    let observation = match profile {
        "begin" => Observation::Empty,
        "native_point" => Observation::Points(vec![tx.get("docs", &key)?]),
        "savepoints" => {
            let mut results = Vec::new();
            for _ in 0..8 {
                let point = tx.savepoint();
                results.push(tx.get("docs", &key)?);
                tx.rollback_to(point)?;
            }
            Observation::Points(results)
        }
        "sql_point" | "sql_batch" => {
            let mut results = Vec::new();
            for _ in 0..if profile == "sql_batch" { 8 } else { 1 } {
                results.push(db_sql::execute(
                    &mut tx,
                    "SELECT id, title FROM docs WHERE id = $1",
                    &key,
                )?);
            }
            Observation::Sql(results)
        }
        "sql_count" => Observation::Sql(vec![db_sql::execute(
            &mut tx,
            "SELECT COUNT(*) AS n FROM docs",
            &[],
        )?]),
        "sql_join" => Observation::Sql(vec![db_sql::execute(
            &mut tx,
            "SELECT d.id, d.title, s.name FROM docs d JOIN suppliers s ON d.supplier = s.id WHERE d.id = $1",
            &key,
        )?]),
        "search" => Observation::Search(tx.search("docs", "text", "cotton OR linen", 20)?),
        "graph" => Observation::Graph(tx.traverse(
            "edges",
            &vec![Value::Int((id % 8) as i64)],
            1,
            false,
        )?),
        "staged_put" => {
            let row = document(id, sequence + 1);
            tx.put("docs", row.clone())?;
            Observation::Staged(tx.get("docs", &key)?, row)
        }
        "durable_put" | "write_batch" => {
            let count = if profile == "write_batch" { 8 } else { 1 };
            let mut expected = Vec::new();
            // The fixture has at least eight rows; wrapping is unnecessary for these keys.
            for offset in 0..count {
                let row = document(
                    if profile == "write_batch" { offset } else { id },
                    sequence + 1,
                );
                tx.put("docs", row.clone())?;
                expected.push(row);
            }
            return Ok(Observation::Receipt(
                tx.commit(format!("{profile}-{sequence}"))?,
                expected,
            ));
        }
        _ => return Err(db_core::Error::Unsupported("benchmark profile".into())),
    };
    tx.rollback()?;
    Ok(observation)
}

fn verify(
    observation: &Observation,
    profile: &str,
    id: usize,
    rows: usize,
) -> Result<(), Box<dyn Error>> {
    match observation {
        Observation::Empty => {}
        Observation::Points(points) => {
            for point in points {
                if point.as_ref().map(LabeledRow::values) != Some(document(id, 0)) {
                    return Err("point result differs from generated oracle".into());
                }
            }
        }
        Observation::Sql(results) => {
            for result in results {
                let expected = if profile == "sql_count" {
                    vec![Value::Int(rows as i64)]
                } else {
                    let mut row = vec![Value::Int(id as i64), document(id, 0)["title"].clone()];
                    if profile == "sql_join" {
                        row.push(Value::Text(format!("supplier-{}", id % 8)));
                    }
                    row
                };
                if result.rows != vec![expected] {
                    return Err("SQL result differs from generated oracle".into());
                }
            }
        }
        Observation::Search(result) => {
            let expected = search_oracle(rows);
            if result.hits.len() != expected.len()
                || result.hits.iter().zip(expected).any(|(hit, (id, score))| {
                    hit.key != vec![Value::Int(id as i64)]
                        || (hit.score - score).abs() > 1e-12
                        || !hit.score.is_finite()
                        || hit.row.values() != document(id, 0)
                })
            {
                return Err("search ranking differs from symmetric generated corpus".into());
            }
        }
        Observation::Graph(result) => {
            let expected: Vec<_> = (0..rows)
                .filter(|target| target % 8 == id % 8)
                .map(|target| {
                    let mut row = document(target, 0);
                    row.insert(
                        "__edge_id".into(),
                        Value::Array(vec![Value::Int(target as i64)]),
                    );
                    row
                })
                .collect();
            if result
                .rows
                .iter()
                .map(LabeledRow::values)
                .collect::<Vec<_>>()
                != expected
            {
                return Err("graph result differs from generated oracle".into());
            }
        }
        Observation::Staged(actual, expected) => {
            if actual.as_ref().map(LabeledRow::values).as_ref() != Some(expected) {
                return Err("staged write did not read its own value".into());
            }
        }
        Observation::Receipt(receipt, _) if !receipt.durable => {
            return Err("write was not durable".into());
        }
        Observation::Receipt(_, _) => {}
    }
    Ok(())
}

fn verify_committed(
    db: &Database,
    session: &Session,
    observation: &Observation,
) -> Result<(), Box<dyn Error>> {
    if let Observation::Receipt(_, expected) = observation {
        let mut tx = db.begin(session)?;
        for row in expected {
            let actual = tx.get("docs", &vec![row["id"].clone()])?;
            if actual.as_ref().map(LabeledRow::values).as_ref() != Some(row) {
                return Err("committed row differs from write oracle".into());
            }
        }
        tx.rollback()?;
    }
    Ok(())
}

fn search_oracle(rows: usize) -> Vec<(usize, f64)> {
    let mut expected: Vec<_> = (0..rows)
        .map(|id| {
            let df = if id.is_multiple_of(2) {
                rows.div_ceil(2)
            } else {
                rows / 2
            } as f64;
            // All documents have length two and exactly one occurrence of their query term.
            (id, (1.0 + (rows as f64 - df + 0.5) / (df + 0.5)).ln())
        })
        .collect();
    expected.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    expected.truncate(rows.min(20));
    expected
}

#[derive(Serialize)]
struct Run {
    rows: usize,
    repeat: usize,
    profile: String,
    attempted: usize,
    succeeded: usize,
    errors: BTreeMap<String, usize>,
    p50_ns: u64,
    p95_ns: u64,
    p99_ns: u64,
}

fn percentile(sorted: &[u64], percent: usize) -> u64 {
    sorted[(sorted.len() * percent).div_ceil(100).max(1) - 1]
}

fn main() -> Result<(), Box<dyn Error>> {
    let options = Options::parse()?;
    fs::create_dir(&options.output)?;
    let mut csv = BufWriter::new(File::create(options.output.join("latencies.csv"))?);
    writeln!(csv, "rows,repeat,profile,iteration,latency_ns,outcome")?;
    let mut runs = Vec::new();
    for &rows in &options.rows {
        for repeat in 0..options.repeats {
            let path = options.output.join(format!("database-{rows}-{repeat}"));
            let (db, session) = fixture(&path, rows)?;
            for profile in PROFILES {
                let mut random = Seeded::new(options.seed);
                for iteration in 0..options.warmup {
                    let id = random.choose(rows);
                    let observation = exercise(&db, &session, profile, id, iteration)?;
                    verify(&observation, profile, id, rows)?;
                    verify_committed(&db, &session, &observation)?;
                }
                let mut latencies = Vec::new();
                let mut errors = BTreeMap::new();
                let mut succeeded = 0;
                for iteration in 0..options.iterations {
                    let id = random.choose(rows);
                    let started = Instant::now();
                    let result = exercise(&db, &session, profile, id, options.warmup + iteration);
                    let elapsed = u64::try_from(started.elapsed().as_nanos())?;
                    latencies.push(elapsed);
                    let result = result
                        .map_err(|e| -> Box<dyn Error> { Box::new(e) })
                        .and_then(|observation| {
                            verify(black_box(&observation), profile, id, rows)?;
                            verify_committed(&db, &session, &observation)
                        });
                    let outcome = match result {
                        Ok(()) => {
                            succeeded += 1;
                            "ok".to_owned()
                        }
                        Err(error) => {
                            let error = error.to_string().replace([',', '\n', '\r'], " ");
                            *errors.entry(error.clone()).or_insert(0) += 1;
                            error
                        }
                    };
                    writeln!(
                        csv,
                        "{rows},{repeat},{profile},{iteration},{elapsed},{outcome}"
                    )?;
                }
                latencies.sort_unstable();
                runs.push(Run {
                    rows,
                    repeat,
                    profile: profile.into(),
                    attempted: options.iterations,
                    succeeded,
                    errors,
                    p50_ns: percentile(&latencies, 50),
                    p95_ns: percentile(&latencies, 95),
                    p99_ns: percentile(&latencies, 99),
                });
            }
            db.check_integrity()?;
        }
    }
    csv.flush()?;
    csv.get_ref().sync_all()?;
    let report = serde_json::json!({
        "experimental": true, "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "os": std::env::consts::OS, "architecture": std::env::consts::ARCH,
        "fixture": {"document_counts": options.rows, "suppliers": 8, "edge_count_per_fixture": "same as document count", "seed": options.seed, "repeats": options.repeats, "warmups": options.warmup, "measured_operations": options.iterations},
        "contracts": {"transport": "embedded API; no network/TLS", "security": "non-admin tenant-scoped session with explicit read/write grants", "durability": "encrypted durable database; writes acknowledge after WAL synchronization", "isolation": "serializable", "limits": db_core::Limits::default()},
        "measurement": {"latency": "begin through rollback/commit; result verification, result destruction, CSV and fixture setup excluded", "percentiles": "nearest rank per repeat; all attempts retained", "ordering": "fresh fixture per size/repeat; reads first, staged write rolled back, durable puts and batches last", "sql_batch": "eight SELECTs per transaction", "write_batch": "eight indexed puts per durable transaction; committed values verified outside timing", "staged_put": "indexed put plus own-value read and rollback, no WAL synchronization", "savepoints": "eight native reads with savepoint/rollback-to per transaction", "resources": "CPU/allocation/RSS not measured", "comparability": "paired local development builds, not a PostgreSQL comparison or capacity claim"},
        "runs": runs,
    });
    let mut file = File::create(options.output.join("summary.json"))?;
    serde_json::to_writer_pretty(&mut file, &report)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    println!("{}", options.output.join("summary.json").display());
    if runs.iter().any(|run| !run.errors.is_empty()) {
        return Err("benchmark failures recorded".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_results_and_nearest_rank_are_checked_independently() {
        assert_eq!(percentile(&[10, 20, 30, 40], 50), 20);
        assert_eq!(percentile(&[10, 20, 30, 40], 95), 40);
        let correct = Observation::Points(vec![Some(LabeledRow::input(document(7, 0)))]);
        assert!(verify(&correct, "native_point", 7, 64).is_ok());
        assert!(verify(&correct, "native_point", 8, 64).is_err());
        assert_eq!(search_oracle(9)[0].0, 1);
        assert_eq!(search_oracle(8)[0].0, 0);
    }
}
