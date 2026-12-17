//! The measurement behind the Rust client's driver choice (see ../DRIVERS.md): the same
//! statements through tokio-postgres + deadpool-postgres and through sqlx, and the same
//! FCALL through redis-rs and through fred.
//!
//!   UDB_PG_URL=postgres://… UDB_REDIS_URL=redis://… cargo run --release
//!
//! It makes and drops its own table `udb_driver_bench` and function library `udbbench`.
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

type Fail = Box<dyn std::error::Error + Send + Sync>;

const ROWS: i64 = 10_000;
const POOL: usize = 16;
const POINT: &str =
    "SELECT id, sku, name, price, stock, note, at FROM udb_driver_bench WHERE id = $1";
const RANGE: &str = "SELECT id, sku, name, price, stock, note, at FROM udb_driver_bench WHERE id >= $1 ORDER BY id LIMIT 100";
const UPDATE: &str = "UPDATE udb_driver_bench SET stock = stock + 1 WHERE id = $1 RETURNING id, sku, name, price, stock, note, at";

#[allow(dead_code)]
#[derive(sqlx::FromRow)]
struct Item {
    id: i64,
    sku: String,
    name: String,
    price: i64,
    stock: i64,
    note: Option<String>,
    at: chrono::DateTime<chrono::Utc>,
}

fn item(row: &tokio_postgres::Row) -> Result<Item, tokio_postgres::Error> {
    Ok(Item {
        id: row.try_get(0)?,
        sku: row.try_get(1)?,
        name: row.try_get(2)?,
        price: row.try_get(3)?,
        stock: row.try_get(4)?,
        note: row.try_get(5)?,
        at: row.try_get(6)?,
    })
}

/// Runs `op(i)` `total` times over `tasks` tasks; gives operations per second and the p50
/// and p99 latency in microseconds.
async fn measure<F, Fut>(tasks: usize, total: u64, op: F) -> Result<(f64, u64, u64), Fail>
where
    F: Fn(u64) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Fail>> + Send,
{
    let (op, next) = (Arc::new(op), Arc::new(AtomicU64::new(0)));
    let started = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..tasks {
        let (op, next) = (op.clone(), next.clone());
        handles.push(tokio::spawn(async move {
            let mut taken = Vec::new();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    return Ok::<_, Fail>(taken);
                }
                let at = Instant::now();
                op(i).await?;
                taken.push(at.elapsed());
            }
        }));
    }
    let mut all: Vec<Duration> = Vec::new();
    for handle in handles {
        all.extend(handle.await??);
    }
    let elapsed = started.elapsed().as_secs_f64();
    all.sort();
    let at = |q: f64| all[((all.len() - 1) as f64 * q) as usize].as_micros() as u64;
    Ok((total as f64 / elapsed, at(0.5), at(0.99)))
}

fn report(what: &str, driver: &str, tasks: usize, (rate, p50, p99): (f64, u64, u64)) {
    println!("| {what} | {driver} | {tasks} | {rate:.0} | {p50} | {p99} |");
}

async fn postgres(url: &str) -> Result<(), Fail> {
    let config: tokio_postgres::Config = url.parse()?;
    let manager = deadpool_postgres::Manager::from_config(
        config,
        tokio_postgres::NoTls,
        deadpool_postgres::ManagerConfig {
            recycling_method: deadpool_postgres::RecyclingMethod::Fast,
        },
    );
    let pool = deadpool_postgres::Pool::builder(manager)
        .max_size(POOL)
        .build()?;
    let setup = pool.get().await?;
    setup
        .batch_execute(&format!(
            "DROP TABLE IF EXISTS udb_driver_bench;
             CREATE TABLE udb_driver_bench (id bigint PRIMARY KEY, sku text NOT NULL, name text NOT NULL,
               price bigint NOT NULL, stock bigint NOT NULL, note text, at timestamptz NOT NULL DEFAULT now());
             INSERT INTO udb_driver_bench (id, sku, name, price, stock, note)
               SELECT n, 'sku-' || n, 'Product number ' || n, n * 7, 100, CASE WHEN n % 3 = 0 THEN 'a note' END
               FROM generate_series(1, {ROWS}) n;
             ANALYZE udb_driver_bench;"
        ))
        .await?;
    drop(setup);
    let sqlx_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(POOL as u32)
        .min_connections(POOL as u32)
        // sqlx pings a connection each time it leaves the pool unless told not to; deadpool's
        // fast recycling does not, so neither does here.
        .test_before_acquire(false)
        .connect(url)
        .await?;

    for (what, sql, total) in [
        ("point read", POINT, 60_000u64),
        ("100-row read", RANGE, 12_000),
        ("update returning", UPDATE, 30_000),
    ] {
        for tasks in [1usize, 32] {
            let total = if tasks == 1 { total / 6 } else { total };
            for round in 0..2 {
                // Round 0 warms both: connections open, statements prepared.
                let p = pool.clone();
                let got = measure(tasks, total, move |i| {
                    let p = p.clone();
                    async move {
                        let client = p.get().await?;
                        let statement = client.prepare_cached(sql).await?;
                        let id = (i as i64 * 7919) % (ROWS - 100) + 1;
                        let rows = client.query(&statement, &[&id]).await?;
                        for row in &rows {
                            std::hint::black_box(item(row)?);
                        }
                        Ok(())
                    }
                })
                .await?;
                if round == 1 {
                    report(what, "tokio-postgres + deadpool", tasks, got);
                }
                let p = sqlx_pool.clone();
                let got = measure(tasks, total, move |i| {
                    let p = p.clone();
                    async move {
                        let id = (i as i64 * 7919) % (ROWS - 100) + 1;
                        let rows: Vec<Item> = sqlx::query_as(sql).bind(id).fetch_all(&p).await?;
                        std::hint::black_box(rows);
                        Ok(())
                    }
                })
                .await?;
                if round == 1 {
                    report(what, "sqlx", tasks, got);
                }
            }
        }
    }
    pool.get()
        .await?
        .batch_execute("DROP TABLE udb_driver_bench")
        .await?;
    Ok(())
}

async fn redis_drivers(url: &str) -> Result<(), Fail> {
    use fred::prelude::*;
    let library = "#!lua name=udbbench\nredis.register_function{function_name='udbbench_get', callback=function(keys, args) return redis.call('HGETALL', args[1]) end, flags={'no-writes'}}";
    let mut multiplexed = redis::Client::open(url)?
        .get_multiplexed_async_connection()
        .await?;
    let _: () = redis::cmd("FUNCTION")
        .arg("LOAD")
        .arg("REPLACE")
        .arg(library)
        .query_async(&mut multiplexed)
        .await?;
    let _: () = redis::cmd("HSET")
        .arg("udbbench:row")
        .arg(&["id", "7", "name", "a row of the bench", "note", "some text"])
        .query_async(&mut multiplexed)
        .await?;
    let single = Builder::from_config(Config::from_url(url)?).build()?;
    single.init().await?;
    let pooled = Builder::from_config(Config::from_url(url)?).build_pool(4)?;
    pooled.init().await?;

    for tasks in [1usize, 64] {
        let total = if tasks == 1 { 20_000 } else { 200_000 };
        for round in 0..2 {
            let c = multiplexed.clone();
            let got = measure(tasks, total, move |_| {
                let mut c = c.clone();
                async move {
                    let reply: Vec<String> = redis::cmd("FCALL")
                        .arg("udbbench_get")
                        .arg(0)
                        .arg("udbbench:row")
                        .query_async(&mut c)
                        .await?;
                    std::hint::black_box(reply);
                    Ok(())
                }
            })
            .await?;
            if round == 1 {
                report("FCALL", "redis-rs, multiplexed", tasks, got);
            }
            let c = single.clone();
            let got = measure(tasks, total, move |_| {
                let c = c.clone();
                async move {
                    let reply: Vec<String> = c
                        .fcall("udbbench_get", Vec::<String>::new(), vec!["udbbench:row"])
                        .await?;
                    std::hint::black_box(reply);
                    Ok(())
                }
            })
            .await?;
            if round == 1 {
                report("FCALL", "fred, one connection", tasks, got);
            }
            let c = pooled.clone();
            let got = measure(tasks, total, move |_| {
                let c = c.clone();
                async move {
                    let reply: Vec<String> = c
                        .fcall("udbbench_get", Vec::<String>::new(), vec!["udbbench:row"])
                        .await?;
                    std::hint::black_box(reply);
                    Ok(())
                }
            })
            .await?;
            if round == 1 {
                report("FCALL", "fred, pool of 4", tasks, got);
            }
        }
    }
    let _: () = redis::cmd("FUNCTION")
        .arg("DELETE")
        .arg("udbbench")
        .query_async(&mut multiplexed)
        .await?;
    let _: () = redis::cmd("DEL")
        .arg("udbbench:row")
        .query_async(&mut multiplexed)
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Fail> {
    println!("| operation | driver | tasks | ops/s | p50 µs | p99 µs |");
    println!("| --- | --- | --- | --- | --- | --- |");
    match std::env::var("UDB_PG_URL") {
        Ok(url) => postgres(&url).await?,
        Err(_) => eprintln!("UDB_PG_URL is unset: PostgreSQL drivers not measured"),
    }
    match std::env::var("UDB_REDIS_URL") {
        Ok(url) => redis_drivers(&url).await?,
        Err(_) => eprintln!("UDB_REDIS_URL is unset: Redis drivers not measured"),
    }
    Ok(())
}
