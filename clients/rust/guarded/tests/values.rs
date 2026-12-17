//! Values the generated Rust client holds in types of its own, against a real PostgreSQL
//! named by UDB_PG_URL: Decimal columns of more than 28 digits, of which every digit comes
//! back; lists of lists; and keys that are a Float, an Interval, or five fields.
use guarded::db::*;
use guarded::runtime::{self as rt, Interval, Lists, Numeric, Query};

fn n(text: &str) -> Numeric {
    text.parse().expect("a decimal number")
}

#[tokio::test(flavor = "multi_thread")]
async fn wide_decimals_keep_every_digit() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PG_URL", "numeric").await else {
        return Ok(());
    };
    let schema = testkit::repo("clients/rust/guarded/guarded.udb");
    testkit::run_udb(&["push", &schema, "--datasource", "db", "--url", &url], &[]);
    let db = Db::new(rt::pool(&url, 2)?);

    // What is sent, and what PostgreSQL writes for it at the column's scale.
    let cases = [
        ("1", "0", "0.0000000000"),
        (
            "2",
            "1234567890123456789012345678.0123456789",
            "1234567890123456789012345678.0123456789",
        ),
        (
            "3",
            "-9999999999999999999999999999.9999999999",
            "-9999999999999999999999999999.9999999999",
        ),
        ("4", "0.0000000001", "0.0000000001"),
        ("5", "-0.5", "-0.5000000000"),
        ("6", "10000", "10000.0000000000"),
        ("7", "100000000.00010000", "100000000.0001000000"),
        (
            "99999999999999999999999999999999999999",
            "12.5",
            "12.5000000000",
        ),
    ];
    for (id, sent, _) in cases {
        let made = db
            .ledger()
            .create(LedgerCreate {
                rate: Some(n("0.0625")),
                ..LedgerCreate::new(n(id), n(sent), vec![n(sent), n("-1")])
            })
            .await?;
        assert_eq!(made.amount, n(sent), "the same number");
    }
    for (id, sent, stored) in cases {
        let row = db.ledger().find_one(&n(id)).await?.expect("the row");
        assert_eq!(row.amount.as_str(), stored);
        assert_eq!(row.id.as_str(), id);
        assert_eq!(row.rate.as_ref().map(Numeric::as_str), Some("0.0625"));
        let history: Vec<&str> = row.history.iter().map(Numeric::as_str).collect();
        assert_eq!(history, [stored, "-1.0000000000"]);
        // PostgreSQL agrees it is the number that was sent.
        let same = db
            .ledger()
            .count(ledger::ID.eq(n(id)).and(ledger::AMOUNT.eq(n(sent))))
            .await?;
        assert_eq!(same, 1, "{sent}");
    }
    // Ordered and compared as numbers, not as text.
    let rows = db
        .ledger()
        .find_many(
            Query::new()
                .filter(ledger::AMOUNT.lt(n("0")))
                .order_by(ledger::AMOUNT.asc()),
        )
        .await?;
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["3", "5"]);
    let updated = db
        .ledger()
        .update(
            ledger::ID.eq(n("1")),
            [ledger::RATE.set_null(), ledger::AMOUNT.set(n("7"))],
        )
        .await?;
    assert_eq!(
        (updated[0].rate.clone(), updated[0].amount.as_str()),
        (None, "7.0000000000")
    );
    // More digits than the column holds: PostgreSQL's own refusal, as an error.
    let wide = db
        .ledger()
        .create(LedgerCreate::new(
            n("8"),
            n("12345678901234567890123456789"),
            vec![],
        ))
        .await;
    assert_eq!(wide.unwrap_err().sql_state(), Some("22003"));

    // Equal when the same number; text that is not a number is refused before any statement.
    assert_eq!(n("12.50"), n("012.5"));
    assert_eq!(n("-0.0"), n("0"));
    assert_ne!(n("12.5"), n("-12.5"));
    for bad in ["", "-", "1.", ".5", "1e5", "1,5", "+1", " 1"] {
        assert!(bad.parse::<Numeric>().is_err(), "{bad:?}");
    }
    assert_eq!(serde_json::to_string(&n("1.50")).unwrap(), "\"1.50\"");
    assert!(serde_json::from_str::<Numeric>("\"x\"").is_err());
    Ok(())
}
#[tokio::test(flavor = "multi_thread")]
async fn lists_of_lists_and_wide_keys_round_trip() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PG_URL", "lists").await else {
        return Ok(());
    };
    let schema = testkit::repo("clients/rust/guarded/guarded.udb");
    testkit::run_udb(&["push", &schema, "--datasource", "db", "--url", &url], &[]);
    let pool = rt::pool(&url, 2)?;
    let db = Db::new(pool.clone());
    let hour = Interval {
        micros: 3_600_000_000,
        ..Interval::default()
    };

    // A list of lists is an array of two dimensions, read back as it was sent; a Float is a key.
    let labels = vec![
        vec!["a".to_string(), "b, \"c\"".into()],
        vec!["".into(), "d".into()],
    ];
    let made = db
        .reading()
        .create(ReadingCreate::new(
            1.5,
            hour,
            vec![vec![1_i64, 2, 3], vec![4, 5, 6]],
            labels.clone(),
        ))
        .await?;
    assert_eq!(made.grid.0, [[1, 2, 3], [4, 5, 6]]);
    let found = db
        .reading()
        .find_one(&1.5)
        .await?
        .expect("the row by a Float key");
    assert_eq!((found.labels.0, found.span), (labels, hour));
    let conn = pool.get().await?;
    let stored = conn
        .query_one(
            "SELECT array_dims(grid), grid[2][1], labels[1][2] FROM readings",
            &[],
        )
        .await?;
    assert_eq!(stored.get::<_, String>(0), "[1:2][1:3]");
    assert_eq!(
        (stored.get::<_, i64>(1), stored.get::<_, String>(2)),
        (4, "b, \"c\"".into())
    );
    // No lists at all is the empty array; ragged or empty inner lists are refused, since
    // PostgreSQL has no array for them.
    let empty = db
        .reading()
        .update(reading::AT.eq(1.5), [reading::GRID.set(Lists(vec![]))])
        .await?;
    assert!(empty[0].grid.is_empty());
    for bad in [vec![vec![1_i64], vec![2, 3]], vec![vec![], vec![]]] {
        let refused = db
            .reading()
            .update(reading::AT.eq(1.5), [reading::GRID.set(Lists(bad))])
            .await;
        assert!(refused.unwrap_err().to_string().contains("one length"));
    }
    // An array of another shape, written by other means, is an error and not a guess.
    conn.batch_execute("UPDATE readings SET grid = '{1,2}'")
        .await?;
    assert!(db.reading().find_one(&1.5).await.is_err());

    // A key of five fields, one an Interval: by key, by page, and a relation over all five.
    for c in [1_i64, 2, 3] {
        db.slot()
            .create(SlotCreate::new(1_i64, 1_i64, c, "x", hour))
            .await?;
    }
    db.mark()
        .create(MarkCreate::new(1_i64, 1_i64, 1_i64, 2_i64, "x", hour))
        .await?;
    let key = (1, 1, 2, "x".to_string(), hour);
    assert!(db.slot().find_one(&key).await?.is_some());
    let page = db
        .slot()
        .find_page(rt::Cond::default(), Some(key), 5)
        .await?;
    assert_eq!(page.rows.iter().map(|s| s.c).collect::<Vec<_>>(), [3]);
    let mut marks = db.mark().find_many(Query::new()).await?;
    db.load_mark_slot(&mut marks).await?;
    assert_eq!(marks[0].slot.as_ref().map(|s| s.c), Some(2));
    let mut slots = db
        .slot()
        .find_many(where_slot_marks(mark::ID.eq(1)))
        .await?;
    db.load_slot_marks(&mut slots).await?;
    assert_eq!((slots.len(), slots[0].marks.len()), (1, 1));
    Ok(())
}
