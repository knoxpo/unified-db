//! Server-path probe: one connection, sequential requests over the ordinary mutual-TLS protocol.
//!
//! `cargo run --release --locked -p db-client --example server_probe -- /path/to/client.json`
//!
//! Expects an empty database and an administrative identity. Prints one JSON document of mean
//! latencies. Development evidence only; no performance promise.
use db_client::{Client, ClientConfig, request_id};
use db_core::{Row, Value, wire::Operation};
use std::{error::Error, time::Instant};

#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const ROWS: usize = 100_000;
const SIDE_ROWS: usize = 20_000;
const CHUNK: usize = 1000;

fn int(value: usize) -> Value {
    Value::Int(value as i64)
}

/// Mean microseconds per call and calls per second.
fn timed(
    count: usize,
    mut operation: impl FnMut(usize) -> Result<(), Box<dyn Error>>,
) -> Result<serde_json::Value, Box<dyn Error>> {
    let started = Instant::now();
    for n in 0..count {
        operation(n)?;
    }
    let seconds = started.elapsed().as_secs_f64();
    Ok(serde_json::json!({
        "operations": count,
        "mean_us": seconds * 1e6 / count as f64,
        "per_second": count as f64 / seconds,
    }))
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: server_probe CLIENT_JSON")?;
    let config: ClientConfig = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut client = Client::connect(&config)?;
    // `server_probe CLIENT_JSON get|select|put SECONDS`: a steady load for a profiler.
    if let (Some(mode), Some(seconds)) = (std::env::args().nth(2), std::env::args().nth(3)) {
        let _ = client.sql(
            None,
            "CREATE TABLE spin (id INTEGER PRIMARY KEY, v TEXT NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
            vec![],
        );
        for id in 0..1000 {
            let row = Row::from([
                ("id".into(), int(id)),
                ("v".into(), Value::Text("v".into())),
            ]);
            let table = "spin".into();
            client.execute(None, request_id(), Operation::Put { table, row })?;
        }
        let started = Instant::now();
        let mut count = 0usize;
        while started.elapsed().as_secs_f64() < seconds.parse::<f64>()? {
            let id = int(count % 1000);
            match mode.as_str() {
                "get" => {
                    let (table, key) = ("spin".into(), vec![id]);
                    client.execute(None, request_id(), Operation::Get { table, key })?;
                }
                "put" => {
                    let row = Row::from([("id".into(), id), ("v".into(), Value::Text("w".into()))]);
                    let table = "spin".into();
                    client.execute(None, request_id(), Operation::Put { table, row })?;
                }
                "in" => {
                    let keys = (0..10).map(|n| int((count + n * 31) % 1000)).collect();
                    client.sql(
                        None,
                        "SELECT id FROM spin WHERE id IN ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
                        keys,
                    )?;
                }
                _ => {
                    client.sql(None, "SELECT id, v FROM spin WHERE id = $1", vec![id])?;
                }
            }
            count += 1;
        }
        println!(
            "{mode}: {:.1} us mean",
            started.elapsed().as_secs_f64() * 1e6 / count as f64
        );
        return Ok(());
    }
    for ddl in [
        "CREATE TABLE plain (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, body TEXT NOT NULL)",
        "CREATE INDEX plain_grp ON plain (grp)",
        "CREATE TABLE batched (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, body TEXT NOT NULL)",
        "CREATE TABLE uniq (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE)",
        "CREATE TABLE small (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        "CREATE TABLE child (id INTEGER PRIMARY KEY, small INTEGER NOT NULL REFERENCES small (id))",
        "CREATE TABLE kv (id INTEGER PRIMARY KEY, v TEXT NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
    ] {
        client.sql(None, ddl, vec![])?;
    }
    let mut report = serde_json::Map::new();
    let mut load = |client: &mut Client,
                    name: &str,
                    rows: usize,
                    sql: &str,
                    row: &dyn Fn(usize) -> Vec<Value>|
     -> Result<(), Box<dyn Error>> {
        let started = Instant::now();
        for start in (0..rows).step_by(CHUNK) {
            if std::env::var_os("PROBE_TRACE").is_some() {
                eprintln!("{name} {start} {:.2}s", started.elapsed().as_secs_f64());
            }
            let tx = client.begin()?;
            for id in start..rows.min(start + CHUNK) {
                client.sql(Some(tx), sql, row(id))?;
            }
            client.commit(tx, request_id())?;
        }
        let seconds = started.elapsed().as_secs_f64();
        report.insert(
            name.into(),
            serde_json::json!({"rows": rows, "rows_per_second": rows as f64 / seconds}),
        );
        Ok(())
    };
    let body = |id: usize| Value::Text(format!("body of row {id}"));
    load(
        &mut client,
        "load_small",
        100,
        "INSERT INTO small VALUES ($1,$2)",
        &|id| vec![int(id), Value::Text(format!("name-{id}"))],
    )?;
    load(
        &mut client,
        "load_plain_1000_inserts_per_transaction",
        ROWS,
        "INSERT INTO plain VALUES ($1,$2,$3)",
        &|id| vec![int(id), int(id / 10), body(id)],
    )?;
    load(
        &mut client,
        "load_unique",
        SIDE_ROWS,
        "INSERT INTO uniq VALUES ($1,$2)",
        &|id| vec![int(id), Value::Text(format!("u{id}@example.com"))],
    )?;
    load(
        &mut client,
        "load_foreign_key",
        SIDE_ROWS,
        "INSERT INTO child VALUES ($1,$2)",
        &|id| vec![int(id), int(id % 100)],
    )?;
    load(
        &mut client,
        "load_memory_only",
        SIDE_ROWS,
        "INSERT INTO kv VALUES ($1,$2)",
        &|id| vec![int(id), Value::Text(format!("value-{id}"))],
    )?;

    // The bulk path: one request carrying 1,000 inserts, applied as one transaction.
    let started = Instant::now();
    for start in (0..SIDE_ROWS).step_by(CHUNK) {
        let operations = (start..start + CHUNK)
            .map(|id| Operation::Insert {
                table: "batched".into(),
                row: Row::from([
                    ("id".into(), int(id)),
                    ("grp".into(), int(id / 10)),
                    ("body".into(), body(id)),
                ]),
            })
            .collect();
        client.atomic_batch(request_id(), operations)?;
    }
    report.insert(
        "load_plain_one_request_per_1000_rows".into(),
        serde_json::json!({
            "rows": SIDE_ROWS,
            "rows_per_second": SIDE_ROWS as f64 / started.elapsed().as_secs_f64(),
        }),
    );

    let pick = |n: usize, rows: usize| (n * 7919 + 13) % rows;
    let mut add = |name: &str, value: serde_json::Value| report.insert(name.into(), value);
    add(
        "memory_only_put",
        timed(20_000, |n| {
            let id = pick(n, SIDE_ROWS);
            let row = Row::from([
                ("id".into(), int(id)),
                ("v".into(), Value::Text(format!("value-{n}"))),
            ]);
            client.execute(
                None,
                request_id(),
                Operation::Put {
                    table: "kv".into(),
                    row,
                },
            )?;
            Ok(())
        })?,
    );
    add(
        "memory_only_get",
        timed(20_000, |n| {
            let key = vec![int(pick(n, SIDE_ROWS))];
            client.execute(
                None,
                request_id(),
                Operation::Get {
                    table: "kv".into(),
                    key,
                },
            )?;
            Ok(())
        })?,
    );
    add(
        "durable_update_commit",
        timed(300, |n| {
            client.sql(
                None,
                "UPDATE plain SET body = $2 WHERE id = $1",
                vec![int(pick(n, ROWS)), Value::Text(format!("changed {n}"))],
            )?;
            Ok(())
        })?,
    );
    for (name, count, sql, params) in [
        (
            "select_primary_key",
            5000,
            "SELECT id, body FROM plain WHERE id = $1",
            1,
        ),
        (
            "select_index_10_rows",
            2000,
            "SELECT id FROM plain WHERE grp = $1",
            1,
        ),
        (
            "select_in_list_10",
            2000,
            "SELECT id FROM plain WHERE id IN ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            10,
        ),
        (
            "select_join_by_key",
            2000,
            "SELECT c.id, p.name FROM child c JOIN small p ON c.small = p.id WHERE c.id = $1",
            1,
        ),
        (
            "select_order_limit_10",
            2000,
            "SELECT id FROM plain ORDER BY id LIMIT 10",
            0,
        ),
        (
            "select_range_100_rows",
            2000,
            "SELECT id, grp FROM plain WHERE id >= $1 AND id < $1 + 100 ORDER BY id",
            1,
        ),
        (
            "sort_100k_rows_limit_20",
            100,
            "SELECT id, grp FROM plain ORDER BY grp DESC, id LIMIT 20",
            0,
        ),
        (
            "group_20k_rows_100_groups",
            100,
            "SELECT small, COUNT(*), SUM(small * id) FROM child GROUP BY small ORDER BY small",
            0,
        ),
    ] {
        let rows = match name {
            "select_join_by_key" => SIDE_ROWS,
            "select_index_10_rows" => ROWS / 10,
            _ => ROWS,
        };
        let result = timed(count, |n| {
            let params = (0..params)
                .map(|offset| int((pick(n, rows) + offset * 31) % rows))
                .collect();
            client.sql(None, sql, params)?;
            Ok(())
        })?;
        add(name, result);
    }
    let report = serde_json::json!({
        "experimental": true,
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "transport": "one mutual-TLS connection, one request at a time, loopback",
        "rows": {"plain": ROWS, "uniq_child_kv_batched": SIDE_ROWS},
        "results": report,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
