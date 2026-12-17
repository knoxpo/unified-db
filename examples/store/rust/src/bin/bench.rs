//! The same statements through the generated Rust client that go/bench/main.go sends
//! through the generated Go client, timed the same way. ../bench.sh runs both.
//!   STORE_DATABASE_URL=postgres://... cargo run --release --bin bench
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use store_db::runtime::{self as rt, Cond, Query};
use store_db::store::*;

const PRODUCTS: i64 = 2000;
const CONNECTIONS: usize = 16;

/// Runs `op(i)` `total` times over `tasks` tasks and prints operations per second and the
/// p50 and p99 latency in microseconds.
async fn measure<F, Fut>(what: &str, tasks: usize, total: i64, op: F) -> rt::Result<()>
where
    F: Fn(i64) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = rt::Result<()>> + Send,
{
    let op = Arc::new(op);
    // The first tenth warms up: connections open, statements prepared.
    for (round, total) in [(0, total / 10), (1, total)] {
        let next = Arc::new(AtomicI64::new(0));
        let started = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..tasks {
            let (op, next) = (op.clone(), next.clone());
            handles.push(tokio::spawn(async move {
                let mut taken = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= total {
                        return Ok::<_, rt::Error>(taken);
                    }
                    let at = Instant::now();
                    op(i).await?;
                    taken.push(at.elapsed());
                }
            }));
        }
        let mut all: Vec<Duration> = Vec::new();
        for handle in handles {
            all.extend(handle.await.map_err(rt::Error::other)??);
        }
        let elapsed = started.elapsed().as_secs_f64();
        all.sort();
        let at = |q: f64| all[((all.len() - 1) as f64 * q) as usize].as_micros();
        if round == 1 {
            println!(
                "| {what} | Rust | {tasks} | {:.0} | {} | {} |",
                total as f64 / elapsed,
                at(0.5),
                at(0.99)
            );
        }
    }
    Ok(())
}

fn id(i: i64) -> i64 {
    (i * 7919) % (PRODUCTS - 100) + 1
}

#[tokio::main]
async fn main() -> rt::Result<()> {
    let url = std::env::var("STORE_DATABASE_URL")
        .map_err(|_| rt::Error::other("set STORE_DATABASE_URL"))?;
    let db = Db::new(rt::pool(&url, CONNECTIONS)?);
    db.stock_event().delete(Cond::all()).await?;
    db.customer().delete(Cond::all()).await?;
    db.product().delete(Cond::all()).await?;
    db.category().delete(Cond::all()).await?;
    db.supplier().delete(Cond::all()).await?;
    db.category()
        .create(CategoryCreate::new(1, "Hardware"))
        .await?;
    let specs = || Specs {
        weight_g: 12,
        color: Some("silver".into()),
        attribute: [("thread".to_string(), "M6x1.0".to_string())].into(),
    };
    for chunk in (1..=PRODUCTS).collect::<Vec<_>>().chunks(200) {
        let rows = chunk.iter().map(|&n| {
            ProductCreate::new(
                n,
                1,
                format!("SKU-{n}"),
                format!("Product number {n}"),
                "Zinc plated hex bolt for wood and metal.",
                n * 7,
                100,
                specs(),
            )
        });
        db.product().create_many(rows.collect()).await?;
    }
    let supplier = Arc::new(AtomicI64::new(0));

    for tasks in [1usize, 32] {
        let scale = if tasks == 1 { 1 } else { 5 };
        let d = db.clone();
        measure("read one row by key", tasks, 8000 * scale, move |i| {
            let d = d.clone();
            async move {
                std::hint::black_box(d.product().find_first(product::ID.eq(id(i))).await?);
                Ok(())
            }
        })
        .await?;
        let d = db.clone();
        measure(
            "read one row by key, find_one",
            tasks,
            8000 * scale,
            move |i| {
                let d = d.clone();
                async move {
                    std::hint::black_box(d.product().find_one(&id(i)).await?);
                    Ok(())
                }
            },
        )
        .await?;
        let d = db.clone();
        measure("read 100 rows", tasks, 2000 * scale, move |i| {
            let d = d.clone();
            async move {
                let query = Query::new()
                    .filter(product::ID.gte(id(i)))
                    .order_by(product::ID.asc())
                    .limit(100);
                std::hint::black_box(d.product().find_many(query).await?);
                Ok(())
            }
        })
        .await?;
        let d = db.clone();
        measure(
            "update one row, returning it",
            tasks,
            4000 * scale,
            move |i| {
                let d = d.clone();
                async move {
                    std::hint::black_box(
                        d.product()
                            .update(product::ID.eq(id(i)), [product::STOCK.set(i)])
                            .await?,
                    );
                    Ok(())
                }
            },
        )
        .await?;
        let (d, next) = (db.clone(), supplier.clone());
        measure(
            "insert one row, returning it",
            tasks,
            4000 * scale,
            move |_| {
                let (d, next) = (d.clone(), next.clone());
                async move {
                    let n = next.fetch_add(1, Ordering::Relaxed) + 1;
                    std::hint::black_box(
                        d.supplier().create(SupplierCreate::new(n, "Acme")).await?,
                    );
                    Ok(())
                }
            },
        )
        .await?;
        let d = db.clone();
        measure(
            "transaction: read, then update",
            tasks,
            2000 * scale,
            move |i| {
                let d = d.clone();
                async move {
                    d.tx(|tx| async move {
                        let found = tx.product().find_first(product::ID.eq(id(i))).await?;
                        let stock = found.map_or(0, |p| p.stock) + 1;
                        tx.product()
                            .update(product::ID.eq(id(i)), [product::STOCK.set(stock)])
                            .await?;
                        Ok(())
                    })
                    .await
                }
            },
        )
        .await?;
    }
    db.product().delete(Cond::all()).await?;
    db.category().delete(Cond::all()).await?;
    db.supplier().delete(Cond::all()).await?;
    Ok(())
}
