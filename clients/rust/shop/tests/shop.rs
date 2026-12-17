//! Actions in the generated Rust client of ../../typescript/test/action/shop.udb, one crate
//! over both of its datasources: UDB_PG_URL names a PostgreSQL server and UDB_REDIS_URL a
//! Redis (its database 8, which must be empty), and the built udb pushes the schema. The Go
//! and TypeScript clients are held to the same (clients/go/action/action_test.go,
//! clients/typescript/test/action.test.ts).
use chrono::{DateTime, TimeZone, Utc};
use shop::main::*;
use shop::runtime::{self as rt, Query};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const REF: &str = "00010203-0405-0607-0809-0a0b0c0d0eff";

fn joined() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap() + chrono::Duration::milliseconds(678)
}

/// A Redis that records what it is sent, and fails its `fail_at`-th command.
#[derive(Default)]
struct Recorder {
    sent: Mutex<Vec<Vec<String>>>,
    calls: AtomicUsize,
    fail_at: usize,
}

impl rt::Redis for Recorder {
    async fn command(&self, mut args: Vec<String>) -> Result<(), String> {
        if self.calls.fetch_add(1, Ordering::SeqCst) + 1 == self.fail_at {
            return Err("connection lost".into());
        }
        // The version differs from run to run.
        let mut shape: serde_json::Value = serde_json::from_str(&args[4]).unwrap();
        assert!(
            shape["v"]
                .as_str()
                .is_some_and(|v| v.parse::<i64>().is_ok())
        );
        shape["v"] = "…".into();
        args[4] = shape.to_string();
        self.sent.lock().unwrap().push(args);
        Ok(())
    }
}

/// A database of the test's own with the schema's PostgreSQL datasource pushed to it.
async fn database(name: &str) -> Option<(Db, testkit::Pool)> {
    let url = testkit::scratch("UDB_PG_URL", name).await?;
    let schema = testkit::repo("clients/typescript/test/action/shop.udb");
    let env = [
        ("UDB_PG_URL", url.as_str()),
        ("UDB_REDIS_URL", "redis://127.0.0.1:1"),
    ];
    testkit::run_udb(&["push", &schema, "--datasource", "main"], &env);
    Some((Db::new(rt::pool(&url, 4).unwrap()), testkit::pool(&url, 1)))
}

async fn seed(db: &Db) -> rt::Result<()> {
    let ann = CustomerCreate {
        joined: Some(joined()),
        ..CustomerCreate::new(1, "Ann \"A\" é", Tier::Gold)
    };
    db.customer().create(ann).await?;
    db.customer()
        .create(CustomerCreate::new(2, "Bo", Tier::Standard))
        .await?;
    for ((id, customer, total), count) in [(7, 1, 2.5), (3, 1, 1e-7), (5, 2, 4.0)]
        .into_iter()
        .zip([1, 2, 1])
    {
        assert_eq!(db.place(id, customer, total).await?, Some(count));
    }
    Ok(())
}

/// How many writes wait in the outbox.
async fn queued(pool: &testkit::Pool) -> i64 {
    let conn = pool.get().await.unwrap();
    let row = conn
        .query_one(r#"SELECT count(*) FROM "public"."_udb_outbox""#, &[])
        .await
        .unwrap();
    row.get(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_returns_what_the_tables_read_and_queues_its_redis_writes() -> rt::Result<()> {
    let Some((db, admin)) = database("shop").await else {
        return Ok(());
    };
    let redis = Recorder::default();
    seed(&db).await?;

    // A row, rows and a value come back as the tables return them.
    let ann = db.customer().find_one(&1).await?.unwrap();
    let got = db.sign_in(&redis, 1, "s1", REF.parse().unwrap()).await?;
    assert_eq!(got.as_ref(), Some(&ann));
    assert!(ann.tier == Tier::Gold && ann.joined == Some(joined()));
    assert_eq!(db.find(404).await?, None);
    let bo = db.find(2).await?.unwrap();
    assert!(bo.name == "Bo" && bo.joined.is_none());
    let want = db
        .order()
        .find_many(
            Query::new()
                .filter(order::CUSTOMER_ID.eq(1))
                .order_by(order::ID.asc()),
        )
        .await?;
    assert_eq!(want.len(), 2);
    assert_eq!(db.orders(1).await?, want);
    assert!(db.orders(404).await?.is_empty());
    assert_eq!(db.spent(1).await?, Some(2.5000001));
    assert_eq!(db.spent(404).await?, Some(0.0));

    // Each queued write is one call of the redis datasource's library, with the values as
    // the text the key-value clients store, and is gone from the outbox once made.
    db.sign_out(&redis, "s1").await?;
    let text = |parts: &[&str]| parts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    let seen = format!("{{\"Timestamp\":{}}}", joined().timestamp_micros());
    let sent = vec![
        text(&[
            "FCALL",
            "udb_cache_apply",
            "0",
            "Session",
            r#"{"f":["token","customerId","tier","note","seenAt","ref","ok","score"],"op":"set","v":"…"}"#,
            r#"{"Text":"s1"}"#,
            r#"{"Int":1}"#,
            r#"{"Text":"gold"}"#,
            r#"{"Text":"Ann \"A\" é"}"#,
            &seen,
            r#"{"Uuid":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255]}"#,
            r#"{"Bool":true}"#,
            r#"{"Float":1.5}"#,
        ]),
        text(&[
            "FCALL",
            "udb_cache_apply",
            "0",
            "Session",
            r#"{"op":"delete","v":"…"}"#,
            r#"{"Text":"s1"}"#,
        ]),
    ];
    assert_eq!(*redis.sent.lock().unwrap(), sent);
    assert_eq!(queued(&admin).await, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_action_writes_nothing_and_a_failed_redis_write_leaves_postgres_committed()
-> rt::Result<()> {
    let Some((db, admin)) = database("shop_failed").await else {
        return Ok(());
    };
    let redis = Recorder {
        fail_at: 2,
        ..Recorder::default()
    };
    seed(&db).await?;
    let exists = |id: i64| {
        let db = db.clone();
        async move { db.order().find_one(&id).await.unwrap().is_some() }
    };

    // Raised in the database: nothing is committed and redis is not called.
    let raised = db
        .sign_in(&redis, 404, "s", REF.parse().unwrap())
        .await
        .unwrap_err();
    assert!(raised.to_string().contains("no such customer"), "{raised}");
    assert_eq!(redis.calls.load(Ordering::SeqCst), 0);

    // The second of two writes fails: the order is committed, the first write is made, and
    // the second waits in the outbox with its error. The next drain makes it.
    let failed = db.welcome(&redis, "w", 2).await.unwrap_err();
    assert!(matches!(&failed, rt::Error::Action { action, .. } if action == "welcome"));
    assert_eq!(
        failed.to_string(),
        "action welcome: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: 1 queued redis writes could not be made and stay queued; the first: connection lost"
    );
    assert!(exists(-2).await && queued(&admin).await == 1);
    assert_eq!(
        redis
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|s| s[5].clone())
            .collect::<Vec<_>>(),
        [r#"{"Text":"w"}"#]
    );
    let recorded = admin.get().await.unwrap();
    let row = recorded
        .query_one(
            r#"SELECT "attempts"::int8, "error" FROM "public"."_udb_outbox""#,
            &[],
        )
        .await?;
    assert_eq!(
        (row.get::<_, i64>(0), row.get::<_, String>(1)),
        (1, "connection lost".to_string())
    );
    drop(recorded);
    assert_eq!(db.drain(&redis).await?, 1);
    assert_eq!(queued(&admin).await, 0);
    assert_eq!(redis.sent.lock().unwrap()[1][5], r#"{"Text":"w-2"}"#);

    // Redis is written after the commit, so not from inside a transaction; an action that
    // only uses PostgreSQL is part of the transaction it is called in.
    let inside = db
        .tx(|tx| async move { tx.sign_out(&redis, "w").await })
        .await
        .unwrap_err();
    assert!(
        inside.to_string().contains("not inside tx or run_as"),
        "{inside}"
    );
    let undone: rt::Result<()> = db
        .tx(|tx| async move {
            assert_eq!(tx.place(50, 2, 1.0).await?, Some(3));
            Err(rt::Error::other("undo"))
        })
        .await;
    assert!(undone.is_err() && !exists(50).await);
    db.tx(|tx| async move { tx.place(51, 2, 1.0).await })
        .await?;
    assert!(exists(51).await);
    Ok(())
}

/// Both datasources in one program: the action's writes go over the redis client's own
/// connection, and the redis client reads the row the action wrote.
#[tokio::test(flavor = "multi_thread")]
async fn an_action_writes_what_the_redis_client_reads() -> rt::Result<()> {
    let Ok(server) = std::env::var("UDB_REDIS_URL") else {
        eprintln!("skipped: set UDB_REDIS_URL");
        return Ok(());
    };
    let Some((db, _)) = database("shop_redis").await else {
        return Ok(());
    };
    let url = format!("{}/8", server.trim_end_matches('/'));
    let mut conn = redis::Client::open(url.as_str())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let size: i64 = redis::cmd("DBSIZE").query_async(&mut conn).await.unwrap();
    assert_eq!(
        size, 0,
        "database 8 of UDB_REDIS_URL must be empty: this test empties it"
    );
    let schema = testkit::repo("clients/typescript/test/action/shop.udb");
    testkit::run_udb(
        &["push", &schema, "--datasource", "cache"],
        &[("UDB_REDIS_URL", &url)],
    );
    let cache = shop::cache::Db::new(conn.clone());
    seed(&db).await?;

    db.sign_in(&conn, 1, "s1", REF.parse().unwrap()).await?;
    let session = cache
        .session()
        .get(&"s1".to_string())
        .await
        .unwrap()
        .unwrap();
    let want = shop::cache::Session {
        token: "s1".into(),
        customer_id: 1,
        tier: shop::cache::Tier::Gold,
        note: Some("Ann \"A\" é".into()),
        seen_at: Some(joined()),
        r#ref: Some(REF.parse().unwrap()),
        ok: true,
        score: 1.5,
    };
    assert_eq!(session, want);
    db.sign_out(&conn, "s1").await?;
    assert_eq!(cache.session().get(&"s1".to_string()).await.unwrap(), None);
    assert_eq!(db.drain(&conn).await?, 0);
    let _: () = redis::cmd("FLUSHDB").query_async(&mut conn).await.unwrap();
    Ok(())
}
