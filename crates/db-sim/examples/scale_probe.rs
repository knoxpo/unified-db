//! Scale probe: how per-operation cost moves with database size.
//!
//! `cargo run --release --locked -p db-sim --example scale_probe -- 1000,10000,100000`
//!
//! Embedded API, one thread, warm, no network or TLS. Prints one JSON document. A profile that
//! fails records its error instead of a latency. Development evidence only; no performance promise.
use db_core::{
    AccessPolicy, Column, DataType, Database, ForeignKey, IndexState, OrderedIndex, Row, Session,
    StoragePolicy, Table, Value,
};
use std::{error::Error, time::Instant};

const CHUNK: usize = 1000;

fn column(name: &str, data_type: DataType) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable: false,
    }
}

fn int(value: usize) -> Value {
    Value::Int(value as i64)
}

fn tables() -> Vec<Table> {
    let mut plain = Table::new(
        "plain",
        vec![
            column("id", DataType::Int),
            column("grp", DataType::Int),
            column("body", DataType::Text),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    plain.indexes.push(OrderedIndex {
        name: "grp".into(),
        columns: vec!["grp".into()],
        unique: false,
        state: IndexState::Ready,
    });
    let mut uniq = Table::new(
        "uniq",
        vec![column("id", DataType::Int), column("email", DataType::Text)],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    uniq.unique.push(vec!["email".into()]);
    let small = Table::new(
        "small",
        vec![column("id", DataType::Int), column("name", DataType::Text)],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    let mut child = Table::new(
        "child",
        vec![column("id", DataType::Int), column("small", DataType::Int)],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    child.foreign_keys.push(ForeignKey {
        columns: vec!["small".into()],
        parent_table: "small".into(),
        parent_columns: vec!["id".into()],
        on_delete: Default::default(),
    });
    let kv = Table::new(
        "kv",
        vec![column("id", DataType::Int), column("v", DataType::Text)],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    );
    vec![plain, uniq, small, child, kv]
}

fn row(table: &str, id: usize) -> Row {
    let second = match table {
        "plain" => ("grp".to_owned(), int(id / 10)),
        "uniq" => (
            "email".to_owned(),
            Value::Text(format!("u{id}@example.com")),
        ),
        "small" => ("name".to_owned(), Value::Text(format!("name-{id}"))),
        "child" => ("small".to_owned(), int(id % 100)),
        _ => ("v".to_owned(), Value::Text(format!("value-{id}"))),
    };
    let mut row = Row::from([("id".to_owned(), int(id)), second]);
    if table == "plain" {
        row.insert("body".into(), Value::Text(format!("body of row {id}")));
    }
    row
}

/// Seconds for the whole load, or the first error and the row it stopped at.
fn load(db: &Database, session: &Session, table: &str, rows: usize) -> serde_json::Value {
    let started = Instant::now();
    for start in (0..rows).step_by(CHUNK) {
        let result = (|| {
            let mut tx = db.begin(session)?;
            for id in start..rows.min(start + CHUNK) {
                tx.insert(table, row(table, id))?;
            }
            tx.commit(format!("load-{table}-{start}"))
        })();
        if let Err(error) = result {
            return serde_json::json!({"failed_after_rows": start, "error": error.to_string()});
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    serde_json::json!({"rows": rows, "seconds": seconds, "rows_per_second": rows as f64 / seconds})
}

/// Median microseconds per operation, or the first error.
fn timed(
    count: usize,
    rows: usize,
    mut operation: impl FnMut(usize, usize) -> Result<(), db_core::Error>,
) -> serde_json::Value {
    let mut latencies = Vec::with_capacity(count);
    for n in 0..count {
        let id = (n * 7919 + 13) % rows;
        let started = Instant::now();
        if let Err(error) = operation(n, id) {
            return serde_json::json!({"error": error.to_string()});
        }
        latencies.push(started.elapsed().as_secs_f64() * 1e6);
    }
    latencies.sort_by(f64::total_cmp);
    serde_json::json!({
        "operations": count,
        "p50_us": latencies[count / 2],
        "p95_us": latencies[count * 95 / 100],
    })
}

fn sql(
    db: &Database,
    session: &Session,
    text: &str,
    parameters: &[Value],
    expected_rows: usize,
) -> Result<(), db_core::Error> {
    let mut tx = db.begin(session)?;
    let result = db_sql::execute(&mut tx, text, parameters)?;
    tx.rollback()?;
    if result.rows.len() == expected_rows {
        Ok(())
    } else {
        Err(db_core::Error::Validation(format!(
            "expected {expected_rows} rows, got {}",
            result.rows.len()
        )))
    }
}

fn probe(rows: usize) -> Result<serde_json::Value, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    // The default 256 MiB admission estimate (payload plus 1 KiB per row) is below 100k-row runs.
    let db = Database::open(directory.path().join("db"), [83; 32])?.with_limits(db_core::Limits {
        instance_bytes: Some(4 << 30),
        ..Default::default()
    });
    let mut tx = db.begin(&db.admin_session("probe"))?;
    for table in tables() {
        let name = table.name.clone();
        tx.create_table(table)?;
        tx.grant(
            "client",
            "probe",
            &name,
            AccessPolicy {
                read: true,
                write: true,
                ..Default::default()
            },
        )?;
    }
    tx.commit("schema")?;
    let session = db.session("client", "probe");
    let s = &session;

    let mut report = serde_json::Map::new();
    report.insert("rows".into(), rows.into());
    report.insert("load_small_100".into(), load(&db, s, "small", 100));
    report.insert("bulk_insert".into(), load(&db, s, "plain", rows));
    report.insert("bulk_insert_fk".into(), load(&db, s, "child", rows));
    report.insert("bulk_insert_unique".into(), load(&db, s, "uniq", rows));
    report.insert("volatile_bulk_insert".into(), load(&db, s, "kv", rows));

    // `SCALE_PROBE_SPIN=in|index|point:SECONDS` repeats one query for a profiler, then stops.
    if let Ok(spin) = std::env::var("SCALE_PROBE_SPIN") {
        let (kind, seconds) = spin
            .split_once(':')
            .ok_or("SCALE_PROBE_SPIN=KIND:SECONDS")?;
        let seconds: f64 = seconds.parse()?;
        let admin = db.admin_session("probe");
        if kind.starts_with("search") {
            // `rows` documents of twelve words from a small vocabulary; "w3" is in most.
            let mut docs = Table::new(
                "docs",
                vec![
                    column("id", DataType::Int),
                    column("body", DataType::Text),
                    column("category", DataType::Text),
                ],
                vec!["id".into()],
                // `SCALE_PROBE_DURABLE=1` keeps the documents on the durable path.
                if std::env::var_os("SCALE_PROBE_DURABLE").is_some() {
                    StoragePolicy::Durable
                } else {
                    StoragePolicy::MemoryOnly
                },
            );
            docs.search
                .push(db_core::SearchIndex::new("text", [("body".into(), 1.0)]));
            let mut tx = db.begin(&admin)?;
            tx.create_table(docs)?;
            tx.create_index(
                "docs",
                db_core::OrderedIndex {
                    name: "docs_category".into(),
                    columns: vec!["category".into()],
                    unique: false,
                    state: db_core::IndexState::Ready,
                },
            )?;
            tx.commit("docs")?;
            for start in (0..rows).step_by(CHUNK) {
                let mut tx = db.begin(&admin)?;
                for id in start..start + CHUNK {
                    let body: Vec<String> = (0..12)
                        .map(|n| format!("w{}", (id * 31 + n * n * 7 + n) % (20 + n * 40)))
                        .collect();
                    tx.insert(
                        "docs",
                        Row::from([
                            ("id".to_owned(), int(id)),
                            ("body".to_owned(), Value::Text(body.join(" "))),
                            ("category".to_owned(), Value::Text(format!("c{}", id % 20))),
                        ]),
                    )?;
                }
                tx.commit(format!("docs-{start}"))?;
            }
            // Durable documents then live in a run on disk, as a long-running server holds them.
            if std::env::var_os("SCALE_PROBE_DURABLE").is_some() {
                db.checkpoint(&admin)?;
            }
        }
        if kind == "sqlinsert" {
            let mut tx = db.begin(&admin)?;
            db_sql::execute(
                &mut tx,
                "CREATE TABLE spun (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, body TEXT NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
                &[],
            )?;
            tx.commit("spun")?;
        }
        let started = Instant::now();
        let mut count = 0usize;
        while started.elapsed().as_secs_f64() < seconds {
            let id = (count * 7919 + 13) % rows;
            match kind {
                "in" => {
                    let keys: Vec<Value> = (0..10).map(|n| int((id + n * 31) % rows)).collect();
                    let text = "SELECT id FROM plain WHERE id IN ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)";
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(&mut tx, text, &keys)?;
                }
                "update" => {
                    // One durable row changed by SQL and committed.
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(
                        &mut tx,
                        "UPDATE plain SET body = $2 WHERE id = $1",
                        &[int(id), Value::Text(format!("changed {count}"))],
                    )?;
                    tx.commit(format!("spin-{count}"))?;
                }
                "search" | "searchfacet" | "searchfilter" => {
                    let request = db_core::SearchRequest {
                        table: "docs".into(),
                        index: "text".into(),
                        query: "w3".into(),
                        filters: if kind == "searchfilter" {
                            vec![db_core::SearchFilter::Equals {
                                field: "category".into(),
                                value: Value::Text("c3".into()),
                            }]
                        } else {
                            vec![]
                        },
                        facets: if kind == "searchfacet" {
                            vec![db_core::SearchFacet::Terms {
                                field: "category".into(),
                                size: 20,
                            }]
                        } else {
                            vec![]
                        },
                        sort: None,
                        offset: 0,
                        limit: Some(20),
                        after: None,
                        highlight: Some(vec![]),
                        snippets: None,
                        distinct: None,
                        stats: vec![],
                    };
                    let mut tx = db.begin(&admin)?;
                    let response = tx.search_request(&request)?;
                    if count == 0 {
                        eprintln!("matches: {}", response.total);
                    }
                }
                "sqlupdate" => {
                    // The same statement shape on a memory-only table: no log, no sync.
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(
                        &mut tx,
                        "UPDATE kv SET v = $2 WHERE id = $1",
                        &[int(id), Value::Text(format!("changed {count}"))],
                    )?;
                    tx.commit(format!("spin-{count}"))?;
                }
                "sort" => {
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(
                        &mut tx,
                        "SELECT id, grp FROM plain ORDER BY grp DESC, id LIMIT 20",
                        &[],
                    )?;
                }
                "group" => {
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(
                        &mut tx,
                        "SELECT small, COUNT(*), SUM(small * id) FROM child GROUP BY small ORDER BY small",
                        &[],
                    )?;
                }
                "range" => {
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(
                        &mut tx,
                        "SELECT id, grp FROM plain WHERE id >= $1 AND id < $2 ORDER BY id",
                        &[int(id), int(id + 100)],
                    )?;
                }
                "put" => {
                    // One memory-only row replaced and committed, as a key-value write.
                    let mut tx = db.begin(&admin)?;
                    tx.put("kv", row("kv", id))?;
                    tx.commit(format!("spin-{count}"))?;
                }
                "insert" => {
                    // A thousand memory-only inserts per transaction: the per-row write path.
                    let mut tx = db.begin(&admin)?;
                    for offset in 0..1000 {
                        tx.put("kv", row("kv", (id + offset) % rows))?;
                    }
                    tx.commit(format!("spin-{count}"))?;
                    count += 999;
                }
                "sqlinsert" => {
                    let mut tx = db.begin(&admin)?;
                    for offset in 0..1000 {
                        let key = rows + count + offset;
                        db_sql::execute(
                            &mut tx,
                            "INSERT INTO spun VALUES ($1,$2,$3)",
                            &[
                                int(key),
                                int(key / 10),
                                Value::Text(format!("body of row {key}")),
                            ],
                        )?;
                    }
                    tx.commit(format!("spin-{count}"))?;
                    count += 999;
                }
                "index" => {
                    let group = [int((id / 10).min(rows / 10 - 1))];
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(&mut tx, "SELECT id FROM plain WHERE grp = $1", &group)?;
                }
                _ => {
                    let mut tx = db.begin(&admin)?;
                    db_sql::execute(
                        &mut tx,
                        "SELECT id, body FROM plain WHERE id = $1",
                        &[int(id)],
                    )?;
                }
            }
            count += 1;
        }
        let mean = started.elapsed().as_secs_f64() * 1e6 / count as f64;
        report.insert(format!("spin_{kind}_mean_us"), mean.into());
        return Ok(report.into());
    }
    let mut add = |name: &str, value: serde_json::Value| report.insert(name.into(), value);
    add(
        "volatile_get",
        timed(2000, rows, |_, id| {
            let mut tx = db.begin(s)?;
            let found = tx.get("kv", &vec![int(id)])?.is_some();
            tx.rollback()?;
            found.then_some(()).ok_or(db_core::Error::NotFound)
        }),
    );
    add(
        "volatile_put_commit",
        timed(2000, rows, |n, id| {
            let mut tx = db.begin(s)?;
            tx.put("kv", row("kv", id))?;
            tx.commit(format!("kv-{n}")).map(|_| ())
        }),
    );
    add(
        "durable_put_commit",
        timed(200, rows, |n, id| {
            let mut tx = db.begin(s)?;
            tx.put("plain", row("plain", id))?;
            tx.commit(format!("plain-{n}")).map(|_| ())
        }),
    );
    add(
        "sql_point",
        timed(2000, rows, |_, id| {
            sql(
                &db,
                s,
                "SELECT id, body FROM plain WHERE id = $1",
                &[int(id)],
                1,
            )
        }),
    );
    add(
        "sql_index_lookup_10_rows",
        timed(500, rows, |_, id| {
            let group = (id / 10).min(rows / 10 - 1);
            sql(
                &db,
                s,
                "SELECT id FROM plain WHERE grp = $1",
                &[int(group)],
                10,
            )
        }),
    );
    add(
        "sql_in_list_10",
        timed(100, rows, |_, id| {
            let keys: Vec<Value> = (0..10).map(|n| int((id + n * 31) % rows)).collect();
            let mut distinct = keys.clone();
            distinct.sort_by_key(|v| match v {
                Value::Int(v) => *v,
                _ => 0,
            });
            distinct.dedup();
            sql(
                &db,
                s,
                "SELECT id FROM plain WHERE id IN ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
                &keys,
                distinct.len(),
            )
        }),
    );
    add(
        "sql_scan_100_row_table",
        timed(100, rows, |_, id| {
            let name = Value::Text(format!("name-{}", id % 100));
            sql(&db, s, "SELECT id FROM small WHERE name = $1", &[name], 1)
        }),
    );
    add(
        "sql_join_point",
        timed(50, rows, |_, id| {
            sql(
                &db,
                s,
                "SELECT c.id, p.name FROM child c JOIN small p ON c.small = p.id WHERE c.id = $1",
                &[int(id)],
                1,
            )
        }),
    );
    add(
        "sql_order_limit_10",
        timed(50, rows, |_, _| {
            sql(&db, s, "SELECT id FROM plain ORDER BY id LIMIT 10", &[], 10)
        }),
    );
    db.check_integrity()?;
    Ok(report.into())
}

fn main() -> Result<(), Box<dyn Error>> {
    let sizes = std::env::args().nth(1).unwrap_or_else(|| "1000".into());
    let mut runs = Vec::new();
    for size in sizes.split(',') {
        let rows: usize = size.parse()?;
        if !(100..=100_000).contains(&rows) || !rows.is_multiple_of(100) {
            return Err("sizes are multiples of 100 between 100 and 100000".into());
        }
        runs.push(probe(rows)?);
    }
    let report = serde_json::json!({
        "experimental": true,
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "os": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
        "transport": "embedded API; no network/TLS",
        "session": "non-admin tenant session with explicit grants",
        "load": "1000 rows per durable transaction unless the table is memory-only",
        "runs": runs,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
