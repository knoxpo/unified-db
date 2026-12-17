//! `shard` in the generated Rust client, against a real Citus server named by UDB_CITUS_URL:
//! a client limited to one shard key value reads and writes that key's rows only, on every
//! path, and leaves reference tables alone.
use sharded::runtime::{self as rt, Cond, Query};
use sharded::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_client_limited_to_a_shard_key_reaches_only_its_rows() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_CITUS_URL", "sharded").await else {
        return Ok(());
    };
    // Citus turns TLS on with a certificate it signs itself, which udb does not trust: this
    // test's server is local, so it is spoken to without.
    let url = format!(
        "{url}{}sslmode=disable",
        if url.contains('?') { '&' } else { '?' }
    );
    let pool = rt::pool(&url, 4)?;
    // A new database has no Citus yet; the push spreads the tables with it.
    pool.get()
        .await?
        .batch_execute("CREATE EXTENSION citus")
        .await?;
    let schema = testkit::repo("clients/rust/sharded/sharded.udb");
    testkit::run_udb(&["push", &schema, "--url", &url], &[]);
    let db = Db::new(pool.clone());

    db.country().create(CountryCreate::new("in")).await?;
    db.country().create(CountryCreate::new("nl")).await?;
    db.customer()
        .create(CustomerCreate::new(1_i64, "Ann"))
        .await?;
    db.customer()
        .create(CustomerCreate::new(2_i64, "Bob"))
        .await?;
    for (customer, id, note) in [
        (1_i64, 1_i64, "red kettle"),
        (1, 2, "blue kettle"),
        (2, 1, "red lamp"),
    ] {
        db.order()
            .create(OrderCreate::new(customer, id, "in", note))
            .await?;
    }

    let one = db.shard(1);
    // Reads: by query, by key, by page, counted, searched, and through relations.
    let orders = one
        .order()
        .find_many(Query::new().order_by(order::ID.asc()))
        .await?;
    assert_eq!(
        orders
            .iter()
            .map(|o| (o.customer_id, o.id))
            .collect::<Vec<_>>(),
        [(1, 1), (1, 2)]
    );
    assert!(one.order().find_one(&(1, 1)).await?.is_some());
    assert!(
        one.order().find_one(&(2, 1)).await?.is_none(),
        "another key's row by key"
    );
    assert_eq!(
        one.order()
            .find_page(Cond::default(), None, 10)
            .await?
            .rows
            .len(),
        2
    );
    assert_eq!(one.order().count(order::NOTE.contains("red")).await?, 1);
    assert_eq!(one.order().search("notes", "red", 10).await?.len(), 1);
    assert_eq!(db.order().search("notes", "red", 10).await?.len(), 2);
    assert_eq!(one.customer().count(Cond::default()).await?, 1);
    let mut customers = db
        .customer()
        .find_many(Query::new().order_by(customer::ID.asc()))
        .await?;
    one.load_customer_orders(&mut customers).await?;
    assert_eq!(
        customers.iter().map(|c| c.orders.len()).collect::<Vec<_>>(),
        [2, 0]
    );
    // Reference tables are not limited.
    assert_eq!(one.country().count(Cond::default()).await?, 2);

    // Create fills the key, and fails on another value without the row standing.
    let made = one
        .order()
        .create(OrderCreate::new(1_i64, 3_i64, "nl", "green kettle"))
        .await?;
    assert_eq!(made.customer_id, 1);
    let other = one
        .order()
        .create(OrderCreate::new(2_i64, 9_i64, "nl", "stray"))
        .await;
    assert!(
        other
            .unwrap_err()
            .to_string()
            .contains("is not the value this client is limited to")
    );
    assert_eq!(
        db.order().count(order::ID.eq(9)).await?,
        0,
        "a refused row stood"
    );

    // Updates and deletes touch the key's rows only, also inside a transaction.
    let changed = one
        .order()
        .update(Cond::all(), [order::COUNTRY.set("nl")])
        .await?;
    assert_eq!(changed.len(), 3);
    assert_eq!(
        db.order().count(order::COUNTRY.eq("in")).await?,
        1,
        "the other key's row"
    );
    let gone = one
        .tx(|tx| async move { tx.order().delete(order::NOTE.contains("kettle")).await })
        .await?;
    assert_eq!(gone, 3);
    assert_eq!(one.order().count(Cond::default()).await?, 0);
    assert_eq!(db.order().count(Cond::default()).await?, 1);
    assert_eq!(db.shard(2).order().count(Cond::default()).await?, 1);
    Ok(())
}

/// Rules the client applies hold on a distributed table: Citus allows nothing volatile in the
/// RETURNING of a write to one, and the check the client adds there is not.
#[tokio::test(flavor = "multi_thread")]
async fn rules_the_client_applies_hold_on_distributed_tables() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_CITUS_URL", "sharded_rules").await else {
        return Ok(());
    };
    let url = format!(
        "{url}{}sslmode=disable",
        if url.contains('?') { '&' } else { '?' }
    );
    let pool = rt::pool(&url, 4)?;
    pool.get()
        .await?
        .batch_execute("CREATE EXTENSION citus")
        .await?;
    rules_hold(&url, pool).await
}

/// The same on a cluster with worker nodes, where the statements run in the workers' own
/// sessions: the auth values `run_as` sets on the coordinator must decide there too.
/// UDB_CITUS_CLUSTER_URL names a database of a coordinator whose workers are added
/// (`citus_add_node`) and to which nothing was pushed; the test leaves its tables in it.
#[tokio::test(flavor = "multi_thread")]
async fn rules_the_client_applies_hold_on_worker_nodes() -> rt::Result<()> {
    let Ok(url) = std::env::var("UDB_CITUS_CLUSTER_URL") else {
        eprintln!("skipped: set UDB_CITUS_CLUSTER_URL");
        return Ok(());
    };
    let pool = rt::pool(&url, 4)?;
    rules_hold(&url, pool.clone()).await?;
    let nodes = pool
        .get()
        .await?
        .query_one(
            "SELECT count(DISTINCT nodename) FROM citus_shards WHERE table_name = '\"Order\"'::regclass",
            &[],
        )
        .await?;
    assert!(
        nodes.get::<_, i64>(0) > 1,
        "the orders are on more than one node"
    );
    Ok(())
}

async fn rules_hold(url: &str, pool: rt::Pool) -> rt::Result<()> {
    let schema = testkit::repo("clients/rust/sharded/sharded.udb");
    testkit::run_udb(&["push", &schema, "--url", url], &[]);
    let db = Db::new(pool.clone());
    let distributed = pool
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM citus_tables WHERE citus_table_type = 'distributed'",
            &[],
        )
        .await?;
    assert_eq!(
        distributed.get::<_, i64>(0),
        2,
        "Customer and Order are spread"
    );

    db.country().create(CountryCreate::new("in")).await?;
    for id in [1_i64, 2] {
        db.customer().create(CustomerCreate::new(id, "c")).await?;
        db.order()
            .create(OrderCreate::new(id, 1_i64, "in", "first"))
            .await?;
    }
    let buyer = |user_id: i64| Auth {
        role: ROLE_BUYER.into(),
        user_id,
    };

    // As a buyer, with and without the client limited to the buyer's shard key.
    for limited in [false, true] {
        let db = if limited { db.shard(1) } else { db.clone() };
        let made = db
            .run_as(buyer(1), |tx| async move {
                assert_eq!(tx.order().count(Cond::default()).await?, 1);
                assert!(
                    tx.order().find_one(&(2, 1)).await?.is_none(),
                    "another buyer's order"
                );
                let made = tx
                    .order()
                    .create(OrderCreate::new(1_i64, 2_i64, "in", "second"))
                    .await?;
                let changed = tx
                    .order()
                    .update(Cond::all(), [order::NOTE.set("edited")])
                    .await?;
                assert_eq!(changed.len(), 2);
                assert_eq!(tx.order().delete(order::ID.eq(2)).await?, 1);
                Ok(made)
            })
            .await?;
        assert_eq!((made.customer_id, made.id), (1, 2), "limited: {limited}");
    }
    // A row for another buyer fails the statement that writes it, by the client's check,
    // and does not stand; so does moving a row to another buyer.
    let other = db
        .run_as(buyer(1), |tx| async move {
            tx.order()
                .create(OrderCreate::new(2_i64, 9_i64, "in", "stray"))
                .await
        })
        .await;
    assert!(
        other
            .unwrap_err()
            .to_string()
            .contains("violates the rules of role buyer for Order")
    );
    let renamed = db
        .run_as(buyer(1), |tx| async move {
            tx.order().update(Cond::all(), [order::ID.set(1_i64)]).await
        })
        .await?;
    assert_eq!(renamed.len(), 1);
    assert_eq!(
        db.order().count(order::ID.eq(9)).await?,
        0,
        "a refused row stood"
    );
    // Only the buyer's own row was ever changed.
    let theirs = db
        .order()
        .find_one(&(2, 1))
        .await?
        .expect("the other buyer's order");
    assert_eq!(theirs.note, "first");
    Ok(())
}
