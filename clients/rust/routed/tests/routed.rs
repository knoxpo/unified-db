//! Read routing in the generated Rust client of ../../go/routed/routed.udb, against a real
//! primary and its streaming standby: UDB_PG_URL names the primary, as a superuser,
//! UDB_PG_REPLICA_URL the standby, and the built udb pushes the schema. Replay is paused on
//! the standby so that it is behind for certain. The Go and TypeScript clients are held to
//! the same (clients/go/routed/routed_test.go, clients/typescript/test/route.test.ts).
use routed::main::*;
use routed::runtime::{self as rt, Cond, Query, Route};
use std::time::Duration;

fn on_standby() -> Route {
    Route {
        target: "standby",
        standby: Some("replica".into()),
        pinned: None,
    }
}

fn after_write() -> Route {
    Route {
        target: "primary",
        standby: None,
        pinned: Some("after-write"),
    }
}

async fn run(pool: &testkit::Pool, sql: &str) {
    pool.get().await.unwrap().batch_execute(sql).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_after_a_write_returns_the_write_while_the_standby_is_behind() -> rt::Result<()> {
    let Ok(replica) = std::env::var("UDB_PG_REPLICA_URL") else {
        eprintln!("skipped: set UDB_PG_URL and UDB_PG_REPLICA_URL");
        return Ok(());
    };
    let standby_admin = testkit::pool(&replica, 1);
    run(&standby_admin, "SELECT pg_wal_replay_resume()").await;
    let Some(primary) = testkit::scratch("UDB_PG_URL", "routed").await else {
        return Ok(());
    };
    let replica = testkit::at_database(&replica, "udb_rs_routed");
    // The standby is someone's server, whatever it is called there: the push leaves the
    // cluster alone, and the client checks for itself what it is handed.
    let schema = testkit::repo("clients/go/routed/routed.udb");
    testkit::run_udb(
        &["push", &schema, "--no-cluster"],
        &[("UDB_PG_URL", &primary)],
    );
    let admin = testkit::pool(&primary, 1);
    let caught_up = || async {
        let conn = admin.get().await.unwrap();
        let lsn: String = conn
            .query_one("SELECT pg_current_wal_lsn()::text", &[])
            .await
            .unwrap()
            .get(0);
        let standby = standby_admin.get().await.unwrap();
        for _ in 0..100 {
            let reached = standby
                .query_one(
                    "SELECT pg_last_wal_replay_lsn() >= $1::text::pg_lsn",
                    &[&lsn],
                )
                .await;
            if reached.is_ok_and(|row| row.get::<_, Option<bool>>(0) == Some(true)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the standby did not catch up");
    };
    caught_up().await;
    let pools = || {
        (
            rt::pool(&primary, 4).unwrap(),
            rt::pool(&replica, 4).unwrap(),
        )
    };

    // An address that is not a standby is refused before any call, and so is a standby
    // where the primary belongs.
    let (conn, standby) = pools();
    let refused = Db::new(conn.clone())
        .route(Standbys {
            replica: Some(conn),
        })
        .await;
    assert!(refused.is_err_and(|e| e.to_string().contains("replica is not a standby")));
    let refused = Db::new(standby.clone())
        .route(Standbys {
            replica: Some(standby),
        })
        .await;
    assert!(refused.is_err_and(|e| e.to_string().contains("must be the primary")));

    let (conn, standby) = pools();
    let db = Db::new(conn)
        .route(Standbys {
            replica: Some(standby),
        })
        .await?;
    let notes = || async {
        db.note()
            .find_many(Query::new().order_by(note::ID.asc()))
            .await
    };
    assert!(notes().await?.is_empty());
    assert_eq!(db.routed(), on_standby());

    // Replay stops on the standby: whatever is written now, it cannot show.
    run(&standby_admin, "SELECT pg_wal_replay_pause()").await;
    let written = vec![db.note().create(NoteCreate::new(1, "written")).await?];
    assert_eq!(notes().await?, written);
    assert_eq!(db.routed(), after_write());
    assert_eq!(db.note().count(Cond::default()).await?, 1);
    assert_eq!(db.routed().target, "primary");
    assert_eq!(
        db.note().find_one(&1).await?.map(|n| n.body),
        Some("written".into())
    );
    assert_eq!(db.routed().target, "primary");
    assert_eq!(db.notes().await?, Some(1), "a function that only reads");
    assert_eq!(db.routed().target, "primary");
    // Nothing reached the standby meanwhile but questions about its position.
    let seen = testkit::pool(&replica, 1)
        .get()
        .await
        .unwrap()
        .query_one(r#"SELECT count(*) FROM "Note""#, &[])
        .await?;
    assert_eq!(seen.get::<_, i64>(0), 0, "the standby holds no note yet");

    // Once it has replayed the write, reads return to it, and the function with them.
    run(&standby_admin, "SELECT pg_wal_replay_resume()").await;
    caught_up().await;
    assert_eq!(notes().await?, written);
    assert_eq!(db.routed(), on_standby());
    assert_eq!(db.notes().await?, Some(1));
    assert_eq!(db.routed().target, "standby");

    // A procedure writes: it runs on the primary, and the read after it waits for the standby.
    db.clear().await?;
    assert!(notes().await?.is_empty());
    // Inside a transaction every statement is the primary's, reads included.
    db.tx(|tx| async move {
        tx.note().create(NoteCreate::new(2, "in tx")).await?;
        assert_eq!(
            tx.note().find_many(Query::new()).await?.len(),
            1,
            "a transaction sees its own write"
        );
        Ok(())
    })
    .await?;

    // A transaction that only reads. Behind this client's write the standby is not used:
    // the transaction is the primary's, and the server refuses a write in it.
    run(&standby_admin, "SELECT pg_wal_replay_pause()").await;
    db.note().create(NoteCreate::new(3, "third")).await?;
    db.read(|tx| async move {
        assert_eq!(
            tx.note().count(Cond::default()).await?,
            2,
            "the primary's rows"
        );
        let refused = tx.note().create(NoteCreate::new(4, "refused")).await;
        assert_eq!(refused.unwrap_err().sql_state(), Some("25006"));
        Ok(())
    })
    .await?;
    assert_eq!(db.routed(), after_write());
    // Once the standby shows the write, the transaction is the standby's: one snapshot there.
    run(&standby_admin, "SELECT pg_wal_replay_resume()").await;
    caught_up().await;
    db.read(|tx| async move {
        assert_eq!(
            tx.note().find_many(Query::new()).await?.len(),
            2,
            "the standby's rows"
        );
        Ok(())
    })
    .await?;
    assert_eq!(db.routed(), on_standby());
    // Nothing was written by either: the refused row is nowhere.
    assert_eq!(db.note().count(note::ID.eq(4)).await?, 0);
    // Inside tx there is no transaction of its own to make read-only.
    let nested = db
        .tx(|tx| async move { tx.read(|_| async { Ok(()) }).await })
        .await;
    assert!(nested.is_err_and(|e| e.to_string().contains("read runs its own transaction")));

    // The cluster as the server reports it, by the statement udb stats sends.
    let status = db.cluster().await?;
    assert_eq!(status.role, "primary");
    assert!(status.standbys.iter().all(|s| !s.name.contains("://")));
    Ok(())
}
