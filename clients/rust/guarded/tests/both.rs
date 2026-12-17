//! rules "both" in the generated Rust client, against a real PostgreSQL named by
//! UDB_PG_URL: the push makes the roles and the row security policies, `run_as` switches to
//! the role, and the client applies the same rules to every statement too. Each half is
//! shown at work: a refusal only PostgreSQL makes, and refusals only the client makes.
use guarded::runtime::{self as rt, Cond, Query};
use guarded::strict::*;

fn auth(role: &str, user_id: i64) -> Auth {
    Auth {
        role: role.into(),
        user_id,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn run_as_switches_role_and_applies_the_rules_too() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PG_URL", "guarded_both").await else {
        return Ok(());
    };
    let schema = testkit::repo("clients/rust/guarded/guarded.udb");
    testkit::run_udb(
        &["push", &schema, "--datasource", "strict", "--url", &url],
        &[],
    );
    let pool = rt::pool(&url, 4)?;
    let db = Db::new(pool.clone());
    // The database guards the tables itself: policies, and the roles to switch to.
    let conn = pool.get().await?;
    let guarded = conn
        .query_one(
            "SELECT (SELECT count(*) FROM pg_policies), (SELECT count(*) FROM pg_roles WHERE rolname IN ('reader', 'auditor'))",
            &[],
        )
        .await?;
    assert!(
        guarded.get::<_, i64>(0) > 0,
        "rules \"both\" makes policies"
    );
    assert_eq!(guarded.get::<_, i64>(1), 2, "and the roles");

    let (ann, bob) = (1_i64, 2_i64);
    db.owner()
        .create_many(vec![
            OwnerCreate::new(ann, "Ann"),
            OwnerCreate::new(bob, "Bob"),
        ])
        .await?;
    db.note()
        .create_many(vec![
            NoteCreate::new(101_i64, ann, "mine"),
            NoteCreate::new(102_i64, bob, "theirs"),
        ])
        .await?;

    // Reads see the role's rows on every path, a nested transaction included.
    db.run_as(auth(ROLE_READER, ann), |tx| async move {
        let notes = tx.note().find_many(Query::new()).await?;
        assert_eq!(notes.iter().map(|n| n.id).collect::<Vec<_>>(), [101]);
        assert!(tx.note().find_one(&102).await?.is_none());
        assert_eq!(
            tx.note()
                .find_page(Cond::default(), None, 10)
                .await?
                .rows
                .len(),
            1
        );
        let by_bob = where_note_owner(owner::NAME.eq("Bob"));
        assert_eq!(tx.note().count(by_bob).await?, 0, "a hidden owner matched");
        let mut owners = tx.owner().find_many(Query::new()).await?;
        tx.load_owner_notes(&mut owners).await?;
        assert_eq!((owners.len(), owners[0].notes.len()), (1, 1));
        let nested = tx
            .tx(|inner| async move { inner.note().count(Cond::default()).await })
            .await?;
        assert_eq!(nested, 1);
        Ok(())
    })
    .await?;
    let reading = db
        .run_as_read(auth(ROLE_READER, bob), |tx| async move {
            tx.note().count(Cond::default()).await
        })
        .await?;
    assert_eq!(reading, 1);

    // What the rules allow goes through both: the statement the client writes for a
    // checking role runs as that role, under the policies.
    let changed = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.note()
                .create(NoteCreate::new(103_i64, ann, "new"))
                .await?;
            tx.note()
                .update(Cond::all(), [note::BODY.set("edited")])
                .await
        })
        .await?;
    assert_eq!(changed.iter().map(|n| n.id).collect::<Vec<_>>(), [101, 103]);

    // The database's half: a new row for another owner is refused by the policy's check
    // (SQLSTATE 42501), which PostgreSQL makes before the client's own check is reached.
    let create = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.note().create(NoteCreate::new(104_i64, bob, "x")).await
        })
        .await;
    assert_eq!(create.unwrap_err().sql_state(), Some("42501"));
    let moved = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.note()
                .update(note::ID.eq(101), [note::OWNER_ID.set(bob)])
                .await
        })
        .await;
    assert_eq!(moved.unwrap_err().sql_state(), Some("42501"));
    assert_eq!(
        db.note().count(note::ID.eq(104)).await?,
        0,
        "a refused row stood"
    );

    // The client's half: refusals made before anything is sent.
    let denied = |result: rt::Result<u64>| match result {
        Err(rt::Error::Denied(message)) => message,
        other => panic!("not refused by the client: {other:?}"),
    };
    let set = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            let rows = tx.note().update(Cond::all(), [note::STARS.set(9)]).await?;
            Ok(rows.len() as u64)
        })
        .await;
    assert!(denied(set).contains("may not set \"stars\" of Note"));
    let delete = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.note().delete(Cond::all()).await
        })
        .await;
    assert!(denied(delete).contains("may not delete Note"));
    let raw = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            let cond = Cond::raw("\"id\" = ?", vec![rt::arg(102_i64)]);
            tx.note().count(cond).await.map(|n| n as u64)
        })
        .await;
    assert!(denied(raw).contains("not checked by the client"));
    let hidden = db
        .run_as(auth(ROLE_AUDITOR, ann), |tx| async move {
            tx.note().delete(note::STARS.gt(-1)).await
        })
        .await;
    assert!(denied(hidden).contains("hides columns from it"));
    // The auditor sees every row, but no statement of its may name `stars`.
    let seen = db
        .run_as(auth(ROLE_AUDITOR, ann), |tx| async move {
            tx.note().count(Cond::default()).await
        })
        .await?;
    assert_eq!(seen, 3);
    let stars = db
        .run_as(auth(ROLE_AUDITOR, ann), |tx| async move {
            tx.note().find_many(Query::new()).await
        })
        .await;
    assert!(stars.is_err(), "a hidden column was read");

    // Outside run_as nothing is filtered, and only Ann's notes changed.
    let notes = db
        .note()
        .find_many(Query::new().order_by(note::ID.asc()))
        .await?;
    let bodies: Vec<&str> = notes.iter().map(|n| n.body.as_str()).collect();
    assert_eq!(bodies, ["edited", "theirs", "edited"]);
    Ok(())
}
