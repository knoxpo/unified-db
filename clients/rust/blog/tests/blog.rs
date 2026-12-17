//! The generated Rust client of ../../go/blog.udb against a real PostgreSQL with pgvector:
//! UDB_PGVECTOR_URL names the server, and the built udb (cargo build -p udb, or UDB_BIN)
//! pushes the schema to a database this test makes. The Go client is held to the same
//! (clients/go/client_test.go).
use blog::runtime::{self as rt, Cond, Metric, Query, Vector};
use blog::*;
use std::time::Duration;

fn titles(posts: &[Post]) -> Vec<&str> {
    posts.iter().map(|p| p.title.as_str()).collect()
}

fn meta(tags: &[&str], minutes: i64, featured: Option<bool>) -> PostMeta {
    PostMeta {
        tags: tags.iter().map(|t| t.to_string()).collect(),
        minutes,
        featured,
    }
}

#[test]
fn conditions_number_their_arguments_and_keep_values_out_of_the_text() {
    let cond = post::VIEWS.gte(5).and(
        post::TITLE
            .contains("50%_off")
            .or(post::ID.in_list([1, 2]).not()),
    );
    assert_eq!(
        cond.to_sql(),
        r#"("views" >= $1 AND ("title" LIKE $2 OR NOT ("id" = ANY($3))))"#
    );
    let raw = Cond::raw(r#""meta" ?? 'tags' AND "views" > ?"#, vec![rt::arg(3_i64)]);
    assert_eq!(raw.to_sql(), r#"("meta" ? 'tags' AND "views" > $1)"#);
    // Text the program wrote stays one condition, whatever it holds: an OR in it cannot
    // escape what is added beside it, such as a page's key or a shard key.
    let either = Cond::raw(r#""id" = 1 OR "id" = 2"#, vec![]).and(post::VIEWS.eq(3));
    assert_eq!(
        either.to_sql(),
        r#"(("id" = 1 OR "id" = 2) AND "views" = $1)"#
    );
    assert_eq!(Cond::default().and(Cond::all()).to_sql(), "TRUE");
    assert!(Cond::default().not().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn generated_client_on_postgres() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PGVECTOR_URL", "blog").await else {
        return Ok(());
    };
    testkit::run_udb(
        &["push", &testkit::repo("clients/go/blog.udb"), "--url", &url],
        &[],
    );
    let db = Db::new(rt::pool(&url, 4)?);

    // Update and delete refuse the default condition.
    assert!(matches!(
        db.user().delete(Cond::default()).await,
        Err(rt::Error::Invalid(_))
    ));
    assert!(
        db.post()
            .update(Cond::default(), [post::VIEWS.set(1)])
            .await
            .is_err()
    );

    // Defaults come from the database: id, role, created_at.
    let ann = db
        .user()
        .create(UserCreate {
            role: Some(Role::Admin),
            ..UserCreate::new("ann@example.com", "Ann")
        })
        .await?;
    let bob = db
        .user()
        .create(UserCreate::new("bob@example.com", "Bob"))
        .await?;
    let cy = db
        .user()
        .create(UserCreate::new("cy@example.com", "Cy"))
        .await?;
    assert!(!ann.id.is_nil() && ann.role == Role::Admin && bob.role == Role::Member);
    assert!(ann.created_at.timestamp() > 1_700_000_000);

    // A batch: every row in one transaction, pipelined, returned in the order given.
    let posts = vec![
        PostCreate {
            embedding: Some(Vector(vec![1.0, 0.0, 0.0])),
            ..PostCreate::new(
                1,
                ann.id,
                "Postgres as a graph store",
                "Recursive queries walk edges.",
                meta(&["graph"], 4, None),
            )
        },
        PostCreate {
            embedding: Some(Vector(vec![0.0, 1.0, 0.0])),
            ..PostCreate::new(
                2,
                ann.id,
                "Typed JSON columns",
                "The database checks the shape.",
                meta(&["json"], 9, Some(true)),
            )
        },
        PostCreate {
            embedding: Some(Vector(vec![0.9, 0.1, 0.0])),
            ..PostCreate::new(
                3,
                bob.id,
                "Vector search basics",
                "Nearest neighbors by cosine distance.",
                meta(&["vector"], 6, None),
            )
        },
        PostCreate::new(4, bob.id, "No embedding", "Plain.", meta(&[], 1, None)),
    ];
    let stored = db.post().create_many(posts.clone()).await?;
    assert_eq!(
        stored.iter().map(|p| p.id).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    for (stored, given) in stored.iter().zip(&posts) {
        assert!(
            stored.views == 0 && stored.meta == given.meta && stored.embedding == given.embedding
        );
    }
    // A batch with a row the database refuses leaves none of its rows.
    let refused = db
        .post()
        .create_many(vec![
            PostCreate::new(5, ann.id, "kept?", "no", meta(&[], 1, None)),
            PostCreate::new(1, ann.id, "taken", "no", meta(&[], 1, None)),
        ])
        .await;
    assert_eq!(refused.unwrap_err().sql_state(), Some("23505"));
    assert_eq!(db.post().count(Cond::all()).await?, 4);

    // By primary key, with a statement that is prepared once and reused.
    assert_eq!(
        db.post().find_one(&2).await?.map(|p| p.title),
        Some("Typed JSON columns".into())
    );
    assert_eq!(db.post().find_one(&99).await?, None);
    assert_eq!(
        db.user().find_one(&bob.id).await?.map(|u| u.name),
        Some("Bob".into())
    );

    // As a reader, Bob sees his own posts only and may not change them; nothing outlives
    // the transaction, so the client sees every post again afterwards.
    let reader = || Auth {
        role: ROLE_READER.into(),
        user_id: bob.id,
    };
    let seen = std::sync::Mutex::new(Vec::new());
    let refused = db
        .run_as(reader(), |tx| async {
            let tx = tx;
            let mine = tx
                .post()
                .find_many(Query::new().order_by(post::ID.asc()))
                .await?;
            *seen.lock().unwrap() = mine.iter().map(|p| p.title.clone()).collect();
            tx.post().update(Cond::all(), [post::VIEWS.set(1)]).await
        })
        .await;
    assert_eq!(refused.unwrap_err().sql_state(), Some("42501"));
    assert_eq!(
        *seen.lock().unwrap(),
        ["Vector search basics", "No embedding"]
    );
    assert_eq!(db.post().count(Cond::all()).await?, 4);
    // The same in a transaction that only reads: the rows are the reader's, and a write is
    // refused for the transaction it is in.
    let refused = db
        .run_as_read(reader(), |tx| async move {
            let mine = tx.post().find_many(Query::new()).await?;
            assert_eq!(mine.len(), 2);
            tx.post().update(Cond::all(), [post::VIEWS.set(1)]).await
        })
        .await;
    assert_eq!(refused.unwrap_err().sql_state(), Some("25006"));
    let refused = db
        .read(|tx| async move { tx.post().update(Cond::all(), [post::VIEWS.set(1)]).await })
        .await;
    assert_eq!(refused.unwrap_err().sql_state(), Some("25006"));
    let undeclared = Auth {
        role: "postgres".into(),
        user_id: bob.id,
    };
    let refused = db.run_as(undeclared, |_| async { Ok(()) }).await;
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("not a role of the schema")
    );
    db.tx(|tx| async move {
        assert!(
            tx.run_as(reader(), |_| async { Ok(()) }).await.is_err(),
            "run_as inside a transaction"
        );
        Ok(())
    })
    .await?;

    // Conditions, ordering, offset paging, count.
    let found = db
        .post()
        .find_many(
            Query::new()
                .filter(
                    post::AUTHOR_ID
                        .eq(ann.id)
                        .or(post::TITLE.contains_fold("VECTOR")),
                )
                .order_by(post::ID.desc())
                .limit(2)
                .offset(1),
        )
        .await?;
    assert_eq!(
        titles(&found),
        ["Typed JSON columns", "Postgres as a graph store"]
    );
    assert_eq!(db.post().count(post::EMBEDDING.is_null()).await?, 1);
    assert_eq!(db.post().find_first(post::ID.eq(99)).await?, None);
    assert_eq!(
        db.post()
            .find_many(post::ID.in_list([1, 3, 99]))
            .await?
            .len(),
        2
    );

    // Cursor paging: pages of three in key order, each with the key the next one starts
    // after; the last page has none.
    let first = db.post().find_page(Cond::default(), None, 3).await?;
    assert_eq!(
        first.rows.iter().map(|p| p.id).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(first.next, Some(3));
    let second = db.post().find_page(Cond::default(), first.next, 3).await?;
    assert_eq!(
        (second.rows.len(), second.rows[0].id, second.next),
        (1, 4, None)
    );
    let filtered = db
        .post()
        .find_page(post::AUTHOR_ID.eq(bob.id), Some(3), 5)
        .await?;
    assert_eq!(titles(&filtered.rows), ["No embedding"]);

    // Update returns the rows as stored; the database refuses JSON without the declared shape.
    let updated = db
        .post()
        .update(post::AUTHOR_ID.eq(ann.id), [post::VIEWS.set(10)])
        .await?;
    assert!(updated.len() == 2 && updated[0].views == 10);
    let bad = db
        .post()
        .create(PostCreate::new(9, ann.id, "bad", "bad", meta(&[], 0, None)))
        .await;
    assert_eq!(bad.unwrap_err().sql_state(), Some("23514"));

    // Full-text search, graph traversal, nearest neighbors.
    let hits = db.post().search("post_text", "graph or vector", 5).await?;
    assert!(
        hits.len() == 2 && hits[0].record.id == 1 && hits[1].record.id == 3 && hits[0].score > 0.0
    );
    assert!(db.post().search("no_such_index", "x", 5).await.is_err());
    db.follows()
        .create(FollowsCreate::new(ann.id, bob.id))
        .await?;
    db.follows()
        .create(FollowsCreate::new(bob.id, cy.id))
        .await?;
    assert_eq!(
        db.follows()
            .find_one(&(ann.id, bob.id))
            .await?
            .map(|f| f.followee_id),
        Some(bob.id)
    );
    let names = |users: Vec<User>| users.into_iter().map(|u| u.name).collect::<Vec<_>>();
    assert_eq!(
        names(db.reach_user_following(&ann.id, 2).await?),
        ["Bob", "Cy"]
    );
    assert_eq!(names(db.reach_user_following(&ann.id, 1).await?), ["Bob"]);
    assert_eq!(
        names(db.reach_user_followers(&cy.id, 2).await?),
        ["Bob", "Ann"]
    );
    assert!(db.reach_user_following(&ann.id, 9).await.is_err());
    let near = db
        .post()
        .nearest(
            post::EMBEDDING,
            Vector(vec![1.0, 0.0, 0.0]),
            Metric::Cosine,
            10,
            Cond::default(),
        )
        .await?;
    assert!(near.len() == 3 && near[0].record.id == 1 && near[1].record.id == 3);
    assert!(near[0].distance == 0.0 && near[1].distance < near[2].distance);
    let near = db
        .post()
        .nearest(
            post::EMBEDDING,
            Vector(vec![1.0, 0.0, 0.0]),
            Metric::L2,
            10,
            post::AUTHOR_ID.eq(bob.id),
        )
        .await?;
    assert!(near.len() == 1 && near[0].record.id == 3);

    // Relations: one query fills a relation on every record, and conditions reach across it.
    let mut users = db
        .user()
        .find_many(Query::new().order_by(user::NAME.asc()))
        .await?;
    db.load_user_posts(&mut users).await?;
    assert_eq!(
        titles(&users[0].posts),
        ["Postgres as a graph store", "Typed JSON columns"]
    );
    assert!(users[2].posts.is_empty());
    let mut with_author = db
        .post()
        .find_many(
            Query::new()
                .filter(where_post_author(user::NAME.eq("Bob")))
                .order_by(post::ID.asc()),
        )
        .await?;
    db.load_post_author(&mut with_author).await?;
    assert_eq!(with_author.len(), 2);
    assert_eq!(
        with_author[0].author.as_ref().map(|a| a.email.as_str()),
        Some("bob@example.com")
    );
    assert_eq!(
        db.user()
            .count(where_user_posts(Cond::default()).not())
            .await?,
        1
    );
    assert_eq!(
        db.user()
            .count(where_user_posts(post::VIEWS.gte(10)))
            .await?,
        1
    );

    // A failed transaction leaves nothing; a committed one keeps its rows; a transaction
    // inside one is a savepoint of it.
    let failed: rt::Result<()> = db
        .tx(|tx| async move {
            tx.post()
                .update(post::ID.eq(1), [post::VIEWS.set(999)])
                .await?;
            Err(rt::Error::other("changed my mind"))
        })
        .await;
    assert_eq!(failed.unwrap_err().to_string(), "changed my mind");
    assert_eq!(db.post().find_one(&1).await?.map(|p| p.views), Some(10));
    db.tx(|tx| async move {
        tx.feed_cache()
            .create(FeedCacheCreate::new(ann.id, vec![3_i64, 1]))
            .await?;
        let inner: rt::Result<()> = tx
            .tx(|inner| async move {
                inner
                    .post()
                    .update(post::ID.eq(2), [post::VIEWS.set(77)])
                    .await?;
                Err(rt::Error::other("only the savepoint"))
            })
            .await;
        assert!(inner.is_err());
        tx.post()
            .update(post::ID.eq(1), [post::VIEWS.set(11)])
            .await?;
        Ok(())
    })
    .await?;
    assert_eq!(
        db.feed_cache()
            .find_first(Query::new())
            .await?
            .map(|c| c.post_ids),
        Some(vec![3, 1])
    );
    assert_eq!(db.post().find_one(&2).await?.map(|p| p.views), Some(10));
    assert_eq!(db.post().find_one(&1).await?.map(|p| p.views), Some(11));

    // The cascade removes what pointed at a deleted user.
    assert_eq!(
        db.user().delete(user::EMAIL.eq("bob@example.com")).await?,
        1
    );
    assert_eq!(db.post().count(Cond::default()).await?, 2);
    Ok(())
}

/// A statement is prepared once per connection and reused, whatever its arguments; and a
/// transaction whose future is dropped half way is rolled back before its connection serves
/// anyone else.
#[tokio::test(flavor = "multi_thread")]
async fn statements_are_reused_and_a_dropped_transaction_rolls_back() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PGVECTOR_URL", "blog_pool").await else {
        return Ok(());
    };
    testkit::run_udb(
        &["push", &testkit::repo("clients/go/blog.udb"), "--url", &url],
        &[],
    );
    // One connection, so what is prepared on it can be counted.
    let pool = rt::pool(&url, 1)?;
    let db = Db::new(pool.clone());
    let ann = db
        .user()
        .create(UserCreate::new("ann@example.com", "Ann"))
        .await?;
    let prepared = || async { pool.get().await.map(|conn| conn.statement_cache.size()) };
    let before = prepared().await?;
    for id in 0..20_i64 {
        db.post().find_one(&id).await?;
        db.post()
            .find_many(
                Query::new()
                    .filter(post::ID.in_list(0..id))
                    .limit(id as u32 + 1),
            )
            .await?;
    }
    assert_eq!(
        prepared().await? - before,
        2,
        "one statement per shape, whatever the values"
    );

    db.post()
        .create(PostCreate::new(
            1,
            ann.id,
            "t",
            "b",
            PostMeta {
                tags: vec![],
                minutes: 1,
                featured: None,
            },
        ))
        .await?;
    let abandoned = tokio::time::timeout(
        Duration::from_millis(200),
        db.tx(|tx| async move {
            tx.post()
                .update(post::ID.eq(1), [post::VIEWS.set(5)])
                .await?;
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(())
        }),
    )
    .await;
    assert!(abandoned.is_err(), "the transaction was dropped while open");
    // The pool's one connection comes back clean: the update is gone and nothing is open.
    assert_eq!(db.post().find_one(&1).await?.map(|p| p.views), Some(0));
    db.post()
        .update(post::ID.eq(1), [post::VIEWS.set(6)])
        .await?;
    assert_eq!(db.post().find_one(&1).await?.map(|p| p.views), Some(6));
    Ok(())
}
