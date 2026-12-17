//! Access rules the generated Rust client applies itself, against a real PostgreSQL named
//! by UDB_PG_URL. The schema (../guarded.udb) says rules "client": the push makes no
//! database role and no policy, so everything refused here is refused by the client's own
//! statements, and what it cannot check it refuses outright.
use guarded::db::*;
use guarded::runtime::{self as rt, Cond, Query};

fn auth(role: &str, user_id: i64) -> Auth {
    Auth {
        role: role.into(),
        user_id,
    }
}

/// The text of the error a call was refused with.
fn refused<T: std::fmt::Debug>(result: rt::Result<T>) -> String {
    result.expect_err("the call is refused").to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn run_as_applies_the_roles_rules_to_every_statement() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PG_URL", "guarded").await else {
        return Ok(());
    };
    let schema = testkit::repo("clients/rust/guarded/guarded.udb");
    testkit::run_udb(&["push", &schema, "--datasource", "db", "--url", &url], &[]);
    let pool = rt::pool(&url, 4)?;
    let db = Db::new(pool.clone());
    // The database itself guards nothing: this database has no policy and no table with row
    // security. (Roles are the server's, and another schema's push may have made its own.)
    let conn = pool.get().await?;
    let guarded = conn
        .query_one(
            "SELECT (SELECT count(*) FROM pg_policies) + (SELECT count(*) FROM pg_class WHERE relrowsecurity)",
            &[],
        )
        .await?;
    assert_eq!(
        guarded.get::<_, i64>(0),
        0,
        "rules \"client\" makes no policy"
    );
    drop(conn);

    let (ann, bob) = (1_i64, 2_i64);
    db.author()
        .create_many(vec![
            AuthorCreate::new(ann, "Ann"),
            AuthorCreate::new(bob, "Bob"),
        ])
        .await?;
    db.post()
        .create_many(vec![
            PostCreate::new(101_i64, ann, "mine"),
            PostCreate::new(102_i64, bob, "theirs"),
        ])
        .await?;

    // Reads see only the role's rows: by key, by query, by page, counted, across a relation
    // in a condition and loaded through one.
    db.run_as(auth(ROLE_READER, ann), |tx| async move {
        let posts = tx.post().find_many(Query::new()).await?;
        assert_eq!(posts.iter().map(|p| p.id).collect::<Vec<_>>(), [101]);
        assert!(tx.post().find_one(&101).await?.is_some());
        assert!(
            tx.post().find_one(&102).await?.is_none(),
            "another's row by key"
        );
        assert_eq!(
            tx.post()
                .find_page(Cond::default(), None, 10)
                .await?
                .rows
                .len(),
            1
        );
        assert_eq!(tx.post().count(Cond::default()).await?, 1);
        // Bob's post exists, but Bob is not an author this reader may read.
        let by_bob = where_post_author(author::NAME.eq("Bob"));
        assert_eq!(tx.post().count(by_bob).await?, 0, "a hidden author matched");
        let mut authors = tx.author().find_many(Query::new()).await?;
        assert_eq!(authors.len(), 1);
        tx.load_author_posts(&mut authors).await?;
        assert_eq!(authors[0].posts.len(), 1);
        Ok(())
    })
    .await?;
    // Unset auth values match nothing rather than everything.
    let none = db
        .run_as(auth(ROLE_READER, 0), |tx| async move {
            tx.post().count(Cond::default()).await
        })
        .await?;
    assert_eq!(none, 0);

    // A transaction opened inside run_as applies the same rules: it is never an unchecked
    // client. So does one that only reads.
    let nested = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.tx(|inner| async move { inner.post().count(Cond::default()).await })
                .await
        })
        .await?;
    assert_eq!(nested, 1);
    let reading = db
        .run_as_read(auth(ROLE_READER, ann), |tx| async move {
            tx.post().count(Cond::default()).await
        })
        .await?;
    assert_eq!(reading, 1);

    // A new or changed row must pass the rule; a denied column or operation is refused.
    let create = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.post().create(PostCreate::new(103_i64, bob, "x")).await
        })
        .await;
    assert!(refused(create).contains("violates the rules of role reader for Post"));
    let moved = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.post()
                .update(post::ID.eq(101), [post::AUTHOR_ID.set(bob)])
                .await
        })
        .await;
    assert!(refused(moved).contains("violates the rules of role reader for Post"));
    let denied = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.post().update(Cond::all(), [post::VIEWS.set(99)]).await
        })
        .await;
    assert!(matches!(denied, Err(rt::Error::Denied(_))), "{denied:?}");
    assert!(refused(denied).contains("may not set \"views\" of Post"));
    let delete = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.post().delete(Cond::all()).await
        })
        .await;
    assert!(refused(delete).contains("may not delete Post"));
    // A model no rule names is reached by no role.
    let ledger = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            tx.ledger().count(Cond::default()).await
        })
        .await;
    assert!(refused(ledger).contains("may not read Ledger"));

    // A refused write never stands, even when the program ignores the error and returns
    // Ok: the database itself failed the statement, so the transaction cannot commit it.
    let ignored = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            let _ = tx.post().create(PostCreate::new(104_i64, bob, "x")).await;
            Ok(())
        })
        .await;
    assert!(ignored.is_err(), "the transaction is aborted");
    let stood = post::ID.eq(104).or(post::ID.eq(103));
    assert_eq!(db.post().count(stood).await?, 0, "a refused write stood");

    // What the rules allow goes through, on the role's rows only.
    let changed = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            let made = tx
                .post()
                .create(PostCreate::new(105_i64, ann, "new"))
                .await?;
            assert_eq!(made.title, "new");
            tx.post()
                .update(Cond::all(), [post::TITLE.set("edited")])
                .await
        })
        .await?;
    assert_eq!(changed.iter().map(|p| p.id).collect::<Vec<_>>(), [101, 105]);

    // The auditor reads every post but not `views`: a statement naming the column fails,
    // and a delete, whose condition could tell hidden values by which rows go, is refused.
    let hidden = db
        .run_as(auth(ROLE_AUDITOR, ann), |tx| async move {
            tx.post().find_many(Query::new()).await
        })
        .await;
    assert_eq!(hidden.unwrap_err().sql_state(), Some("42703"));
    let seen = db
        .run_as(auth(ROLE_AUDITOR, ann), |tx| async move {
            tx.post().count(Cond::default()).await
        })
        .await?;
    assert_eq!(seen, 3);
    let delete = db
        .run_as(auth(ROLE_AUDITOR, ann), |tx| async move {
            tx.post().delete(post::VIEWS.gt(-1)).await
        })
        .await;
    assert!(refused(delete).contains("hides columns from it"));
    assert_eq!(db.post().count(Cond::default()).await?, 3);

    // What the client cannot see into is refused.
    let raw = db
        .run_as(auth(ROLE_READER, ann), |tx| async move {
            let cond = Cond::raw("\"id\" = ?", vec![rt::arg(102_i64)]);
            tx.post().find_many(cond).await
        })
        .await;
    assert!(matches!(raw, Err(rt::Error::Denied(_))), "{raw:?}");
    assert!(refused(raw).contains("not checked by the client"));
    let unknown = db.run_as(auth("postgres", ann), |_| async { Ok(()) }).await;
    assert!(refused(unknown).contains("not a role of the schema"));

    // Outside run_as nothing is filtered, and only Ann's posts changed.
    let posts = db
        .post()
        .find_many(Query::new().order_by(post::ID.asc()))
        .await?;
    let titles: Vec<&str> = posts.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["edited", "theirs", "edited"]);
    assert!(
        db.post()
            .find_many(Cond::raw("\"id\" = ?", vec![rt::arg(102_i64)]))
            .await?
            .len()
            == 1
    );
    Ok(())
}
