//! The Rust client of a redis datasource, generated from ../../typescript/test/kv/cache.udb,
//! against a real Redis: it needs UDB_REDIS_URL (its database 7, which must be empty) and
//! the built udb (cargo build -p udb, or UDB_BIN) to push the schema. The TypeScript and Go
//! clients are held to the same behaviour (clients/typescript/test/kv.test.ts,
//! clients/go/cache/cache_test.go). Do not run them at once against one server: all push the
//! datasource `cache`, and a server holds one library of that name.
use ::cache::cache::*;
use ::cache::runtime_kv::{self as rt, Code, Query, Ttl};
use chrono::{DateTime, TimeZone, Utc};

fn micros(n: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(n).unwrap()
}

/// Database 7 of UDB_REDIS_URL, emptied, with the schema's redis datasource pushed to it.
async fn open() -> Option<(Db, rt::Conn)> {
    let Ok(server) = std::env::var("UDB_REDIS_URL") else {
        eprintln!("skipped: set UDB_REDIS_URL");
        return None;
    };
    let url = format!("{}/7", server.trim_end_matches('/'));
    let mut conn = redis::Client::open(url.as_str())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let size: i64 = redis::cmd("DBSIZE").query_async(&mut conn).await.unwrap();
    assert_eq!(
        size, 0,
        "database 7 of UDB_REDIS_URL must be empty: this test empties it"
    );
    let schema = testkit::repo("clients/typescript/test/kv/cache.udb");
    testkit::run_udb(
        &["push", &schema, "--datasource", "cache"],
        &[("UDB_REDIS_URL", &url)],
    );
    Some((Db::new(conn.clone()), conn))
}

fn code<T>(result: rt::Result<T>) -> Option<Code> {
    result.err().and_then(|e| e.code())
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_unique_values_indexes_defaults_relations_and_routines_hold_together() -> rt::Result<()>
{
    let Some((db, mut redis)) = open().await else {
        return Ok(());
    };
    let outcome = run(&db, &mut redis).await;
    let _: () = redis::cmd("FLUSHDB").query_async(&mut redis).await?;
    outcome
}

async fn run(db: &Db, redis: &mut rt::Conn) -> rt::Result<()> {
    // Every type reads back exactly, an Int beyond 2^53 included; a None field is null.
    let seen =
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap() + chrono::Duration::milliseconds(678);
    let big = 9007199254740993_i64;
    let tags = vec!["a".to_string(), "b".to_string()];
    db.session()
        .set(&SessionInput {
            seen_at: Some(seen),
            ..SessionInput::new("s1", big, Tier::Gold, tags.clone())
        })
        .await?;
    let got = db.session().get(&"s1".to_string()).await?;
    let want = Session {
        token: "s1".into(),
        customer_id: big,
        tier: Tier::Gold,
        tags,
        seen_at: Some(seen),
    };
    assert_eq!(got, Some(want));
    // The text is the one the TypeScript and Go clients store for this row.
    let text: String = redis::cmd("HGET")
        .arg("session:s1")
        .arg("customerId")
        .query_async(redis)
        .await?;
    assert_eq!(text, r#"{"Int":9007199254740993}"#);
    db.session()
        .set(&SessionInput::new(
            "s1",
            7,
            Tier::Standard,
            Vec::<String>::new(),
        ))
        .await?;
    let got = db.session().get(&"s1".to_string()).await?.unwrap();
    assert!(
        got.seen_at.is_none() && got.customer_id == 7,
        "a write is the whole row: {got:?}"
    );
    assert!(matches!(db.session().ttl(&"s1".to_string()).await?, Ttl::Seconds(left) if left <= 60));
    assert!(db.session().expire(&"s1".to_string(), Some(600)).await?);
    let left: i64 = redis::cmd("TTL")
        .arg("session:s1")
        .query_async(redis)
        .await?;
    assert_eq!(left, 600);
    assert!(db.session().expire(&"s1".to_string(), None).await?);
    assert_eq!(db.session().ttl(&"s1".to_string()).await?, Ttl::Forever);
    assert_eq!(db.session().ttl(&"none".to_string()).await?, Ttl::Missing);
    assert!(db.session().delete(&"s1".to_string()).await?);
    assert_eq!(db.session().get(&"s1".to_string()).await?, None);

    // Defaults are filled in the server; a unique value is one row's.
    let first = db.visit().create(&VisitInput::new("t1", 7)).await?;
    assert!(
        !first.id.is_nil() && first.tier == Tier::Standard && first.at.timestamp() > 1_700_000_000
    );
    assert_eq!(
        code(db.visit().create(&VisitInput::new("t1", 8)).await),
        Some(Code::Conflict)
    );
    for (token, customer, at, tier) in [
        ("t2", 7, 20, Some(Tier::Gold)),
        ("t3", 7, 10, None),
        ("t4", 8, 15, None),
    ] {
        db.visit()
            .create(&VisitInput {
                at: Some(micros(at)),
                tier,
                ..VisitInput::new(token, customer)
            })
            .await?;
    }
    let tokens = |rows: Vec<Visit>| rows.into_iter().map(|v| v.token).collect::<Vec<_>>();
    let by_seven = || Query::new().filter(visit::CUSTOMER_ID.eq(7));
    // An index answers equality on its first field and a range on the next, in its order.
    assert_eq!(
        tokens(db.visit().find(by_seven()).await?),
        ["t3", "t2", "t1"]
    );
    assert_eq!(
        tokens(db.visit().find(by_seven().desc().take(2)).await?),
        ["t1", "t2"]
    );
    let range = by_seven()
        .filter(visit::AT.gt(micros(10)))
        .filter(visit::AT.lte(micros(20)));
    assert_eq!(tokens(db.visit().find(range).await?), ["t2"]);
    // A condition no index orders is checked on the rows the index gave.
    assert_eq!(
        tokens(
            db.visit()
                .find(by_seven().filter(visit::TIER.eq(Tier::Gold)))
                .await?
        ),
        ["t2"]
    );
    assert_eq!(
        tokens(db.visit().find(visit::TOKEN.eq("t4")).await?),
        ["t4"]
    );
    assert_eq!(db.visit().count([visit::CUSTOMER_ID.eq(7)]).await?, 3);
    // What no key or index answers is refused, not walked.
    assert_eq!(
        code(db.visit().find(visit::TIER.eq(Tier::Gold)).await),
        Some(Code::Invalid)
    );

    // @@paging(cursor): pages of two, each with the cursor of the one behind it, are the
    // rows once each, in order. @@paging(offset): skip, capped by the model's max.
    let (mut paged, mut after) = (Vec::new(), None::<String>);
    loop {
        let query = match after.take() {
            Some(cursor) => by_seven().take(2).after(cursor),
            None => by_seven().take(2),
        };
        let page = db.visit().find_page(query).await?;
        paged.extend(tokens(page.rows));
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(paged, ["t3", "t2", "t1"]);
    let cursor = db
        .visit()
        .find_page(by_seven().take(1))
        .await?
        .next
        .unwrap();
    let other = Query::new()
        .filter(visit::CUSTOMER_ID.eq(8))
        .take(1)
        .after(cursor);
    assert_eq!(
        code(db.visit().find_page(other).await),
        Some(Code::Invalid),
        "a cursor of another query"
    );
    assert_eq!(
        tokens(db.visit().find(by_seven().skip(1).take(2)).await?),
        ["t2", "t1"]
    );
    assert_eq!(
        code(db.visit().find(by_seven().skip(49).take(2)).await),
        Some(Code::Invalid)
    );
    // A model whose schema picked neither is refused both by the library.
    let by_user = || Query::new().filter(member::USER_ID.eq("c"));
    assert_eq!(
        code(db.member().find(by_user().skip(1).take(1)).await),
        Some(Code::Invalid)
    );
    assert_eq!(
        code(db.member().find_page(by_user().take(1)).await),
        Some(Code::Invalid)
    );

    // An update moves the row's index entries and unique value with it.
    let moved = db
        .visit()
        .update(
            &first.id,
            [
                visit::CUSTOMER_ID.set(8),
                visit::TOKEN.set("t9"),
                visit::NOTE.set("moved"),
            ],
        )
        .await?
        .unwrap();
    assert!(
        moved.customer_id == 8
            && moved.token == "t9"
            && moved.note.as_deref() == Some("moved")
            && moved.at == first.at
    );
    let by_eight = Query::new().filter(visit::CUSTOMER_ID.eq(8));
    assert_eq!(tokens(db.visit().find(by_eight).await?), ["t4", "t9"]);
    assert!(
        db.visit().find(visit::TOKEN.eq("t1")).await?.is_empty(),
        "the old unique value"
    );
    let cleared = db
        .visit()
        .update(&first.id, [visit::NOTE.set_null()])
        .await?
        .unwrap();
    assert_eq!(cleared.note, None);
    let nobody = uuid::Uuid::parse_str("00000000-0000-4000-8000-000000000000").unwrap();
    assert_eq!(
        db.visit().update(&nobody, [visit::NOTE.set("x")]).await?,
        None
    );

    // Routines run in the server, one call each.
    assert_eq!(db.visits(7).await?, Some(2));
    // A loop with `chunk`: the client repeats the call until the rows are done.
    db.mark(7, "seen").await?;
    let noted = db.visit().find(by_seven()).await?;
    assert!(!noted.is_empty() && noted.iter().all(|v| v.note.as_deref() == Some("seen")));
    db.forget(7).await?;
    assert_eq!(db.visits(7).await?, Some(0));

    // A key of several fields; a relation needs its row, and takes its rows with it.
    let member = |team: i64, user: &str, role: &str| MemberInput::new(team, user, role);
    assert_eq!(
        code(db.member().set(&member(1, "a:b", "admin")).await),
        Some(Code::Constraint)
    );
    db.team().set(&TeamInput::new(1, "one")).await?;
    db.team().set(&TeamInput::new(2, "two")).await?;
    for m in [
        member(1, "a:b", "admin"),
        member(1, "c", "dev"),
        member(2, "c", "dev"),
    ] {
        db.member().set(&m).await?;
    }
    let key = (1_i64, "a:b".to_string());
    assert_eq!(
        db.member().get(&key).await?.map(|m| m.role),
        Some("admin".into())
    );
    assert!(db.team().delete(&1).await?);
    assert_eq!(
        db.member().get(&key).await?,
        None,
        "its members went with it"
    );
    let left = db.member().find(by_user()).await?;
    assert_eq!(
        left,
        [Member {
            team_id: 2,
            user_id: "c".into(),
            role: "dev".into()
        }]
    );
    Ok(())
}
