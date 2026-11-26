use std::sync::atomic::{AtomicU64, Ordering};

use db_core::{AccessPolicy, Database, Datum, EdgeType, Error, Provenance, SearchIndex, Value};

use crate::{execute, execute_labeled};

static REQUEST: AtomicU64 = AtomicU64::new(0);

#[test]
fn streaming_queries_fit_a_budget_smaller_than_the_input_and_match_materialized_results() {
    let (_directory, db) = database();
    let session = db.admin_session("catalog");
    let mut setup = db.begin(&session).unwrap();
    execute(&mut setup, "CREATE TABLE stream_items (id INTEGER PRIMARY KEY, parent_id INTEGER, quantity INTEGER, unit INTEGER NOT NULL, note TEXT NOT NULL)", &[]).unwrap();
    execute(
        &mut setup,
        "CREATE TABLE stream_parents (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL)",
        &[],
    )
    .unwrap();
    execute(
        &mut setup,
        "CREATE TABLE stream_customers (id INTEGER PRIMARY KEY, region INTEGER NOT NULL)",
        &[],
    )
    .unwrap();
    for id in 0..512 {
        execute(
            &mut setup,
            "INSERT INTO stream_items VALUES ($1,$2,$3,7,$4)",
            &[
                Value::Int(id),
                if id % 11 == 0 {
                    Value::Null
                } else {
                    Value::Int(id % 32)
                },
                if id % 5 == 0 {
                    Value::Null
                } else {
                    Value::Int(id % 4)
                },
                Value::Text("x".repeat(4096)),
            ],
        )
        .unwrap();
    }
    for id in 0..32 {
        execute(
            &mut setup,
            "INSERT INTO stream_parents VALUES ($1,$2)",
            &[Value::Int(id), Value::Int(id % 4)],
        )
        .unwrap();
    }
    for id in 0..4 {
        execute(
            &mut setup,
            "INSERT INTO stream_customers VALUES ($1,$1)",
            &[Value::Int(id)],
        )
        .unwrap();
    }
    setup.commit("stream-setup").unwrap();
    let bounded = db.clone().with_limits(db_core::Limits {
        transaction_bytes: 128 * 1024,
        ..Default::default()
    });
    assert!(matches!(
        bounded.begin(&session).unwrap().scan("stream_items"),
        Err(Error::ResourceLimit(_))
    ));
    for query in [
        "SELECT COUNT(*) AS n, COUNT(*) AS again FROM stream_items i",
        "SELECT COUNT(*) AS n FROM stream_items i WHERE i.id > 600",
        "SELECT COUNT(*) AS n, COUNT(i.quantity) AS nonnull, SUM(i.quantity * i.unit) AS total, AVG(i.quantity) AS average, MIN(i.quantity) AS minimum, MAX(i.quantity) AS maximum FROM stream_items i",
        "SELECT i.quantity, COUNT(*) AS n, SUM(i.quantity * i.unit) AS total FROM stream_items i GROUP BY i.quantity ORDER BY i.quantity",
        "SELECT i.parent_id, COUNT(*) AS n, SUM(i.quantity * i.unit) AS total FROM stream_items i GROUP BY i.parent_id ORDER BY i.parent_id",
        "SELECT i.quantity, COUNT(*) AS n FROM stream_items i WHERE i.id > 17 GROUP BY i.quantity HAVING COUNT(*) > 1 ORDER BY i.quantity DESC",
        "SELECT i.id, i.quantity FROM stream_items i WHERE i.id > 10 AND i.id <= 60 ORDER BY i.id",
        "SELECT i.id, p.customer_id FROM stream_items i JOIN stream_parents p ON i.parent_id = p.id ORDER BY i.id LIMIT 100 OFFSET 3",
        "SELECT i.id, c.region FROM stream_items i JOIN stream_parents p ON i.parent_id = p.id JOIN stream_customers c ON p.customer_id = c.id ORDER BY i.id LIMIT 100",
        "SELECT i.id, p.customer_id FROM stream_items i LEFT JOIN stream_parents p ON i.parent_id = p.id ORDER BY i.id LIMIT 100",
    ] {
        // Derived outer source forces the existing materialized reference implementation.
        let reference = query.replace("FROM stream_items i", "FROM (SELECT * FROM stream_items) i");
        let expected = run(&db, &reference, &[]).rows;
        assert_eq!(run(&bounded, query, &[]).rows, expected, "{query}");
    }
    let mut too_many_groups = bounded.begin(&session).unwrap();
    assert!(matches!(
        execute(
            &mut too_many_groups,
            "SELECT i.id, COUNT(*) AS n FROM stream_items i GROUP BY i.id",
            &[]
        ),
        Err(Error::ResourceLimit(_))
    ));
    assert!(matches!(
        too_many_groups.commit("over-budget-groups"),
        Err(Error::TransactionFailed)
    ));

    let mut grant = db.begin(&session).unwrap();
    grant
        .grant(
            "stream-reader",
            "catalog",
            "stream_items",
            AccessPolicy {
                read: true,
                denied_fields: ["note".into()].into(),
                using: Some(db_core::Expr::eq(
                    db_core::Expr::column("quantity"),
                    db_core::Expr::Literal(Value::Int(2)),
                )),
                ..Default::default()
            },
        )
        .unwrap();
    grant.commit("stream-grant").unwrap();
    let mut reader = bounded
        .begin(&bounded.session("stream-reader", "catalog"))
        .unwrap();
    let result = execute(
        &mut reader,
        "SELECT COUNT(*) AS n, SUM(quantity * unit) AS total FROM stream_items",
        &[],
    )
    .unwrap();
    let count = (0..512).filter(|id| id % 5 != 0 && id % 4 == 2).count() as i64;
    assert_eq!(
        result.rows,
        vec![vec![Value::Int(count), Value::Int(count * 14)]]
    );
    assert_eq!(
        execute(
            &mut reader,
            "SELECT SUM(LENGTH(note)) FROM stream_items",
            &[]
        ),
        Err(Error::Denied)
    );
}

#[test]
fn disjoint_sql_point_writes_commit_without_retries_but_same_key_and_phantoms_conflict() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE point_writes (id INTEGER PRIMARY KEY, value INTEGER NOT NULL)",
        &[],
    );
    run(
        &db,
        "INSERT INTO point_writes VALUES (1,0),(2,0),(3,0),(4,0)",
        &[],
    );
    let session = db.admin_session("catalog");
    for sql in [
        "UPDATE point_writes SET value = value + 1 WHERE id = $1",
        "DELETE FROM point_writes WHERE id = $1",
    ] {
        let mut first = db.begin(&session).unwrap();
        let mut second = db.begin(&session).unwrap();
        execute(&mut first, sql, &[Value::Int(1)]).unwrap();
        execute(&mut second, sql, &[Value::Int(2)]).unwrap();
        first.commit(format!("{sql}-first")).unwrap();
        second.commit(format!("{sql}-second")).unwrap();
    }
    let mut first = db.begin(&session).unwrap();
    let mut second = db.begin(&session).unwrap();
    execute(
        &mut first,
        "UPDATE point_writes SET value = 9 WHERE id = 3",
        &[],
    )
    .unwrap();
    execute(
        &mut second,
        "UPDATE point_writes SET value = 8 WHERE id = 3",
        &[],
    )
    .unwrap();
    first.commit("same-first").unwrap();
    assert_eq!(second.commit("same-second"), Err(Error::Conflict));
    let mut left = db.begin(&session).unwrap();
    let mut right = db.begin(&session).unwrap();
    execute(
        &mut left,
        "SELECT value FROM point_writes WHERE id = 3",
        &[],
    )
    .unwrap();
    execute(
        &mut right,
        "SELECT value FROM point_writes WHERE id = 4",
        &[],
    )
    .unwrap();
    execute(
        &mut left,
        "UPDATE point_writes SET value = 7 WHERE id = 4",
        &[],
    )
    .unwrap();
    execute(
        &mut right,
        "UPDATE point_writes SET value = 7 WHERE id = 3",
        &[],
    )
    .unwrap();
    left.commit("skew-left").unwrap();
    assert_eq!(right.commit("skew-right"), Err(Error::Conflict));
    let mut absent = db.begin(&session).unwrap();
    execute(
        &mut absent,
        "SELECT value FROM point_writes WHERE id = 99",
        &[],
    )
    .unwrap();
    run(&db, "INSERT INTO point_writes VALUES (99,1)", &[]);
    execute(&mut absent, "INSERT INTO point_writes VALUES (100,1)", &[]).unwrap();
    assert_eq!(absent.commit("absence"), Err(Error::Conflict));
    let mut scan = db.begin(&session).unwrap();
    execute(&mut scan, "SELECT COUNT(*) FROM point_writes", &[]).unwrap();
    run(&db, "INSERT INTO point_writes VALUES (101,1)", &[]);
    execute(
        &mut scan,
        "UPDATE point_writes SET value = 2 WHERE id = 4",
        &[],
    )
    .unwrap();
    assert_eq!(scan.commit("stream-phantom"), Err(Error::Conflict));
    db.check_integrity().unwrap();
}

#[test]
fn object_storage_sql_parameters_share_the_core_file_model() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE files (id INTEGER PRIMARY KEY, attachment OBJECT_STORAGE)",
        &[],
    );
    run(
        &db,
        "INSERT INTO files VALUES (1, $1)",
        &[Value::Bytes(vec![0, 255])],
    );
    assert_eq!(
        run(&db, "SELECT attachment FROM files WHERE id = 1", &[]).rows,
        vec![vec![Value::File(db_core::FileValue::Inline(vec![0, 255]))]]
    );
    for tenant in ["catalog", "empty_tenant"] {
        let mut tx = db.begin(&db.admin_session(tenant)).unwrap();
        assert!(
            execute(
                &mut tx,
                "SELECT attachment FROM files ORDER BY attachment",
                &[]
            )
            .is_err()
        );
        tx.rollback().unwrap();
    }
    run(&db, "UPDATE files SET attachment = NULL WHERE id = 1", &[]);
    assert_eq!(
        run(&db, "SELECT attachment FROM files WHERE id = 1", &[]).rows,
        vec![vec![Value::Null]]
    );
}

#[test]
fn right_join_matches_reversed_left_join_and_retains_nulls_and_duplicates() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE lhs (id INTEGER PRIMARY KEY, k INTEGER)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE rhs (id INTEGER PRIMARY KEY, k INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO lhs VALUES (1, 10), (2, 10), (3, NULL)",
        &[],
    );
    run(
        &db,
        "INSERT INTO rhs VALUES (1, 10), (2, 20), (3, NULL)",
        &[],
    );
    let query = "SELECT l.id AS l, r.id AS r FROM lhs l RIGHT JOIN rhs r ON l.k = r.k ORDER BY l NULLS FIRST, r";
    let actual = run(&db, query, &[]);
    assert_eq!(
        actual.rows,
        vec![
            vec![Value::Null, Value::Int(2)],
            vec![Value::Null, Value::Int(3)],
            vec![Value::Int(1), Value::Int(1)],
            vec![Value::Int(2), Value::Int(1)],
        ]
    );
    let reversed = run(
        &db,
        "SELECT l.id AS l, r.id AS r FROM rhs r LEFT JOIN lhs l ON r.k = l.k ORDER BY l NULLS FIRST, r",
        &[],
    );
    assert_eq!(actual.rows, reversed.rows);
    let fallback = run(
        &db,
        "SELECT l.id AS l, r.id AS r FROM lhs l RIGHT JOIN rhs r ON l.k = r.k AND TRUE ORDER BY l NULLS FIRST, r",
        &[],
    );
    assert_eq!(actual.rows, fallback.rows);
    assert_eq!(
        run(
            &db,
            "SELECT COUNT(*) AS n FROM lhs l RIGHT JOIN rhs r ON l.k = r.k WHERE l.id IS NULL",
            &[]
        )
        .rows,
        vec![vec![Value::Int(2)]]
    );
    run(&db, "DELETE FROM lhs", &[]);
    assert_eq!(
        run(&db, query, &[]).rows,
        vec![
            vec![Value::Null, Value::Int(1)],
            vec![Value::Null, Value::Int(2)],
            vec![Value::Null, Value::Int(3)],
        ]
    );
    assert_eq!(run(&db, "SELECT l.id AS l, r.id AS r, s.id AS s FROM lhs l INNER JOIN rhs r ON l.k = r.k RIGHT JOIN rhs s ON r.k = s.k ORDER BY s", &[]).rows, vec![
        vec![Value::Null, Value::Null, Value::Int(1)], vec![Value::Null, Value::Null, Value::Int(2)], vec![Value::Null, Value::Null, Value::Int(3)],
    ]);
}

#[test]
fn point_select_uses_core_lookup_and_numeric_fallback_preserves_equality() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE points (id INTEGER PRIMARY KEY, body TEXT)",
        &[],
    );
    run(
        &db,
        "INSERT INTO points VALUES (1, 'one'), (2, 'two'), (3, 'three')",
        &[],
    );
    let plan = run(
        &db,
        "EXPLAIN SELECT body FROM points WHERE id = $1",
        &[Value::Int(2)],
    );
    assert!(matches!(&plan.rows[0][0], Value::Text(plan) if plan.contains("Primary-key lookup")));
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let expected = execute(
        &mut tx,
        "SELECT body FROM points WHERE id = $1 AND TRUE",
        &[Value::Int(2)],
    )
    .unwrap();
    let actual = execute(
        &mut tx,
        "SELECT body FROM points WHERE id = $1",
        &[Value::Decimal {
            coefficient: 20,
            scale: 1,
        }],
    )
    .unwrap();
    assert_eq!(actual.rows, expected.rows);
    let bounded = db.with_limits(db_core::Limits {
        rows: 1,
        ..db_core::Limits::default()
    });
    let mut tx = bounded.begin(&bounded.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT body FROM points p WHERE $1 = p.id",
            &[Value::Int(2)]
        )
        .unwrap()
        .rows,
        expected.rows
    );
    assert!(
        execute(&mut tx, "SELECT body FROM points WHERE id = 99", &[])
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(matches!(
        execute(
            &mut tx,
            "SELECT body FROM points WHERE id = 2 AND TRUE",
            &[]
        ),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn optimized_membership_keeps_volatile_absence_and_enforces_field_authority() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE transient (id INTEGER PRIMARY KEY, k INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "CREATE TABLE stable (id INTEGER PRIMARY KEY)", &[]);
    run(&db, "INSERT INTO stable VALUES (1)", &[]);
    let admin = db.admin_session("catalog");
    let mut tx = db.begin(&admin).unwrap();
    for sql in [
        "SELECT COUNT(*) AS n FROM transient WHERE id = 5",
        "SELECT COUNT(*) AS n FROM transient l RIGHT JOIN stable r ON l.id = r.id",
        "SELECT COUNT(*) AS n FROM stable r LEFT JOIN transient l ON l.id = r.id",
    ] {
        let result = execute_labeled(&mut tx, sql, &[]).unwrap();
        assert_eq!(result.relation.provenance, Provenance::Volatile);
        assert_eq!(
            result.relation.rows[0].fields["n"].provenance(),
            Provenance::Volatile
        );
    }
    tx.grant(
        "reader",
        "catalog",
        "stable",
        AccessPolicy {
            read: true,
            denied_fields: std::collections::BTreeSet::from(["id".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("point-grant").unwrap();
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(&mut tx, "SELECT COUNT(*) FROM stable WHERE id = 99", &[]).unwrap_err(),
        Error::Denied
    );
}

fn database() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let database = Database::open(directory.path(), [17; 32]).unwrap();
    (directory, database)
}

fn run(database: &Database, sql: &str, params: &[Value]) -> crate::QueryResult {
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let result = execute(&mut tx, sql, params)
        .unwrap_or_else(|error| panic!("fixture SQL {sql}: {error:?}"));
    tx.commit(format!("sql-{}", REQUEST.fetch_add(1, Ordering::Relaxed)))
        .unwrap();
    result
}

fn fixtures(database: &Database) {
    run(
        database,
        "CREATE TABLE suppliers (id TEXT PRIMARY KEY, name TEXT NOT NULL, verified BOOLEAN NOT NULL)",
        &[],
    );
    run(
        database,
        "CREATE TABLE products (id TEXT PRIMARY KEY, supplier_id TEXT NOT NULL, name TEXT NOT NULL, price INTEGER NOT NULL CHECK (price >= 0), attributes JSON, FOREIGN KEY (supplier_id) REFERENCES suppliers(id))",
        &[],
    );
    run(
        database,
        "INSERT INTO suppliers VALUES ('s1', 'Alpha', true), ('s2', 'Beta', false)",
        &[],
    );
    run(
        database,
        "INSERT INTO products VALUES ('p1', 's1', 'Cotton shirt', 10, JSON '{\"gsm\":180}'), ('p2', 's1', 'Cotton fabric', 20, JSON '{\"gsm\":220}'), ('p3', 's2', 'Polyester', 30, NULL)",
        &[],
    );
}

#[test]
fn prepared_values_and_question_mark_lexical_order() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE values_table (id TEXT PRIMARY KEY, n INTEGER NOT NULL)",
        &[],
    );
    run(
        &database,
        "INSERT INTO values_table VALUES (?, ?)",
        &[
            Value::Text("'; DROP TABLE values_table; --".into()),
            Value::Int(9),
        ],
    );
    let result = run(
        &database,
        "SELECT ? AS projected FROM values_table WHERE n = ?",
        &[Value::Int(7), Value::Int(9)],
    );
    assert_eq!(result.rows, vec![vec![Value::Int(7)]]);
    let result = run(&database, "SELECT '?' AS literal", &[]);
    assert_eq!(result.rows, vec![vec![Value::Text("?".into())]]);
}

#[test]
fn join_group_having_order_and_limit_share_one_snapshot() {
    let (_directory, database) = database();
    fixtures(&database);
    let result = run(
        &database,
        "SELECT s.name AS supplier, COUNT(*) AS count, SUM(p.price) AS total FROM suppliers AS s JOIN products AS p ON s.id = p.supplier_id GROUP BY s.name HAVING COUNT(*) >= 1 ORDER BY total DESC, supplier ASC LIMIT 1",
        &[],
    );
    assert_eq!(result.columns, ["supplier", "count", "total"]);
    assert_eq!(
        result.rows,
        vec![vec![
            Value::Text("Alpha".into()),
            Value::Int(2),
            Value::Int(30)
        ]]
    );
}

#[test]
fn left_join_keeps_null_extended_rows_and_nulls_are_not_equal_predicates() {
    let (_directory, database) = database();
    fixtures(&database);
    run(
        &database,
        "INSERT INTO suppliers VALUES ('s3', 'Gamma', true)",
        &[],
    );
    let result = run(
        &database,
        "SELECT s.id AS supplier, p.id AS product FROM suppliers s LEFT JOIN products p ON s.id = p.supplier_id WHERE p.id IS NULL ORDER BY supplier",
        &[],
    );
    assert_eq!(
        result.rows,
        vec![vec![Value::Text("s3".into()), Value::Null]]
    );
    assert!(
        run(
            &database,
            "SELECT id FROM products WHERE attributes = NULL",
            &[]
        )
        .rows
        .is_empty()
    );
}

#[test]
fn mutations_use_the_core_and_read_own_writes() {
    let (_directory, database) = database();
    fixtures(&database);
    let session = database.admin_session("catalog");
    let mut tx = database.begin(&session).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "UPDATE products SET price = price + $1 WHERE id = $2",
            &[Value::Int(5), Value::Text("p1".into())]
        )
        .unwrap()
        .affected,
        1
    );
    assert_eq!(
        execute(&mut tx, "SELECT price FROM products WHERE id = 'p1'", &[])
            .unwrap()
            .rows,
        vec![vec![Value::Int(15)]]
    );
    assert_eq!(
        execute(
            &mut tx,
            "DELETE FROM products WHERE price BETWEEN 20 AND 30",
            &[]
        )
        .unwrap()
        .affected,
        2
    );
    tx.commit("mutations").unwrap();
    assert_eq!(
        run(&database, "SELECT id FROM products", &[]).rows,
        vec![vec![Value::Text("p1".into())]]
    );
}

#[test]
fn statement_failure_rolls_back_partial_insert_and_requires_savepoint_recovery() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE numbers (id INTEGER PRIMARY KEY, value INTEGER NOT NULL CHECK (value > 0))",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let savepoint = tx.savepoint();
    assert_eq!(
        execute(&mut tx, "INSERT INTO numbers VALUES (1, 1), (2, -1)", &[]).unwrap_err(),
        Error::Constraint
    );
    assert_eq!(
        execute(&mut tx, "SELECT * FROM numbers", &[]).unwrap_err(),
        Error::TransactionFailed
    );
    tx.rollback_to(savepoint).unwrap();
    assert!(
        execute(&mut tx, "SELECT * FROM numbers", &[])
            .unwrap()
            .rows
            .is_empty()
    );
    tx.rollback().unwrap();
}

#[test]
fn unique_and_foreign_keys_are_enforced_from_sql() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE parents (id INTEGER PRIMARY KEY, code TEXT UNIQUE)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE children (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES parents(id))",
        &[],
    );
    run(&database, "INSERT INTO parents VALUES (1, 'a')", &[]);
    let session = database.admin_session("catalog");
    let mut tx = database.begin(&session).unwrap();
    assert_eq!(
        execute(&mut tx, "INSERT INTO parents VALUES (2, 'a')", &[]).unwrap_err(),
        Error::Constraint
    );
    let mut tx = database.begin(&session).unwrap();
    assert_eq!(
        execute(&mut tx, "INSERT INTO children VALUES (1, 9)", &[]).unwrap_err(),
        Error::Constraint
    );
    run(&database, "INSERT INTO children VALUES (1, 1)", &[]);
    let mut tx = database.begin(&session).unwrap();
    assert_eq!(
        execute(&mut tx, "DELETE FROM parents WHERE id = 1", &[]).unwrap_err(),
        Error::Constraint
    );
}

#[test]
fn json_extract_contains_and_membership_compose_with_relational_filters() {
    let (_directory, database) = database();
    fixtures(&database);
    let result = run(
        &database,
        "SELECT id, JSON_VALUE(attributes, '$.gsm', 'INTEGER') AS gsm FROM products WHERE JSON_EXISTS(attributes, '$.gsm') AND JSON_VALUE(attributes, '$.gsm') >= 200 ORDER BY id",
        &[],
    );
    assert_eq!(
        result.rows,
        vec![vec![Value::Text("p2".into()), Value::Int(220)]]
    );
    assert_eq!(run(&database, "SELECT JSON_CONTAINS(JSON '{\"a\":1,\"b\":2}', JSON '{\"a\":1}') AS contains, JSON_MEMBER(JSON '[1,2]', JSON '2') AS member", &[]).rows, vec![vec![Value::Bool(true), Value::Bool(true)]]);
}

#[test]
fn aggregates_preserve_empty_volatile_absence_provenance() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, value INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let result = execute_labeled(
        &mut tx,
        "SELECT COUNT(*) AS count, SUM(value) AS total FROM sessions WHERE value > 1",
        &[],
    )
    .unwrap();
    assert_eq!(result.relation.provenance, Provenance::Volatile);
    assert_eq!(
        result.relation.rows[0].fields["count"].value(),
        &Value::Int(0)
    );
    assert_eq!(
        result.relation.rows[0].fields["count"].provenance(),
        Provenance::Volatile
    );
    assert_eq!(
        result.relation.rows[0].fields["total"].value(),
        &Value::Null
    );
}

#[test]
fn volatile_values_cannot_flow_through_insert_select_or_retained_parameters() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, value INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE archived (id TEXT PRIMARY KEY, value INTEGER)",
        &[],
    );
    run(
        &database,
        "INSERT INTO sessions VALUES ('session', 42)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "INSERT INTO archived SELECT id, value FROM sessions",
            &[]
        )
        .unwrap_err(),
        Error::VolatilePersistence
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let result = execute_labeled(&mut tx, "SELECT value FROM sessions", &[]).unwrap();
    let retained = result.relation.rows[0].fields["value"].clone();
    assert_eq!(
        execute_labeled(
            &mut tx,
            "INSERT INTO archived VALUES ('copied', $1)",
            &[retained]
        )
        .unwrap_err(),
        Error::VolatilePersistence
    );
}

#[test]
fn independent_volatile_read_does_not_taint_later_client_statement() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, value INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE products (id TEXT PRIMARY KEY, value INTEGER)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(
        execute(&mut tx, "SELECT * FROM sessions", &[])
            .unwrap()
            .rows
            .is_empty()
    );
    execute(&mut tx, "INSERT INTO products VALUES ('new', 1)", &[]).unwrap();
    tx.commit("independent").unwrap();
}

#[test]
fn select_limit_and_order_provenance_survive_projection() {
    let (_directory, database) = database();
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let parameter = Datum::derived(Value::Int(1), [Provenance::Volatile]);
    let result = execute_labeled(
        &mut tx,
        "SELECT 9 AS constant ORDER BY $1 LIMIT $1",
        &[parameter],
    )
    .unwrap();
    assert_eq!(result.relation.rows[0].provenance, Provenance::Volatile);
    assert_eq!(
        result.relation.rows[0].fields["constant"].provenance(),
        Provenance::Volatile
    );
}

#[test]
fn hidden_predicates_fail_even_when_table_is_empty() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE secrets (id TEXT PRIMARY KEY, public TEXT, secret TEXT)",
        &[],
    );
    let mut admin = database.begin(&database.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "secrets",
            AccessPolicy {
                read: true,
                write: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("grant").unwrap();
    let mut tx = database
        .begin(&database.session("reader", "catalog"))
        .unwrap();
    assert_eq!(
        execute(&mut tx, "SELECT id FROM secrets WHERE secret IS NULL", &[]).unwrap_err(),
        Error::Denied
    );
}

#[test]
fn updating_visible_fields_preserves_hidden_values() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE secrets (id TEXT PRIMARY KEY, public TEXT, secret TEXT)",
        &[],
    );
    run(
        &database,
        "INSERT INTO secrets VALUES ('a', 'old', 'private')",
        &[],
    );
    let mut admin = database.begin(&database.admin_session("catalog")).unwrap();
    admin
        .grant(
            "editor",
            "catalog",
            "secrets",
            AccessPolicy {
                read: true,
                write: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("grant").unwrap();
    let mut tx = database
        .begin(&database.session("editor", "catalog"))
        .unwrap();
    execute(
        &mut tx,
        "UPDATE secrets SET public = 'new' WHERE id = 'a'",
        &[],
    )
    .unwrap();
    tx.commit("update").unwrap();
    assert_eq!(
        run(&database, "SELECT public, secret FROM secrets", &[]).rows,
        vec![vec![
            Value::Text("new".into()),
            Value::Text("private".into())
        ]]
    );
}

#[test]
fn search_and_graph_functions_compose_with_join_and_json_predicates() {
    let (_directory, database) = database();
    fixtures(&database);
    run(
        &database,
        "CREATE TABLE supplies (id TEXT PRIMARY KEY, supplier TEXT NOT NULL, product TEXT NOT NULL)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    tx.create_search_index(
        "products",
        SearchIndex::new("product_text", [("name".into(), 1.0)]),
    )
    .unwrap();
    tx.commit("search-index").unwrap();
    // The edge descriptor uses the same catalog and canonical table as ordinary rows.
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let mut edge = db_core::Table::new(
        "relationships",
        vec![
            db_core::Column {
                name: "id".into(),
                data_type: db_core::DataType::Text,
                nullable: false,
            },
            db_core::Column {
                name: "supplier".into(),
                data_type: db_core::DataType::Text,
                nullable: false,
            },
            db_core::Column {
                name: "product".into(),
                data_type: db_core::DataType::Text,
                nullable: false,
            },
        ],
        vec!["id".into()],
        db_core::StoragePolicy::Durable,
    );
    edge.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "suppliers".into(),
        to_table: "products".into(),
        from_columns: vec!["supplier".into()],
        to_columns: vec!["product".into()],
    });
    tx.create_table(edge).unwrap();
    tx.commit("edge-type").unwrap();
    run(
        &database,
        "INSERT INTO relationships VALUES ('e1', 's1', 'p1'), ('e2', 's1', 'p2')",
        &[],
    );
    let result = run(
        &database,
        "SELECT p.id AS id, SEARCH_SCORE('products', 'product_text', p.id, $1) AS score FROM products p JOIN suppliers s ON p.supplier_id = s.id WHERE s.verified = true AND SEARCH_MATCH('products', 'product_text', p.id, $1) AND JSON_VALUE(p.attributes, '$.gsm') >= 200 AND GRAPH_EXISTS('relationships', s.id, p.id, 1) ORDER BY score DESC, id",
        &[Value::Text("cotton".into())],
    );
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0][0], Value::Text("p2".into()));
}

#[test]
fn distinct_average_and_empty_count_have_defined_results() {
    let (_directory, database) = database();
    fixtures(&database);
    assert_eq!(
        run(
            &database,
            "SELECT COUNT(DISTINCT supplier_id) AS count, AVG(price) AS average FROM products",
            &[]
        )
        .rows,
        vec![vec![
            Value::Int(2),
            Value::Decimal {
                coefficient: 20_000_000,
                scale: 6
            }
        ]]
    );
    assert_eq!(
        run(
            &database,
            "SELECT DISTINCT supplier_id FROM products ORDER BY supplier_id",
            &[]
        )
        .rows
        .len(),
        2
    );
    assert_eq!(
        run(
            &database,
            "SELECT COUNT(*) AS count FROM products WHERE price < 0",
            &[]
        )
        .rows,
        vec![vec![Value::Int(0)]]
    );
}

#[test]
fn unsupported_constructs_and_ambiguous_columns_never_succeed_silently() {
    let (_directory, database) = database();
    fixtures(&database);
    for sql in [
        "SELECT id FROM products INTERSECT ALL SELECT id FROM products",
        "SELECT id FROM products UNION SELECT id, name FROM products",
        "SELECT id FROM products UNION SELECT id FROM products ORDER BY id",
        "WITH RECURSIVE r AS (SELECT id FROM r) SELECT id FROM r",
        "WITH r (x, y) AS (SELECT id FROM products) SELECT x FROM r",
        "SELECT id FROM products RIGHT JOIN LATERAL (SELECT 1 AS one) AS l ON TRUE",
        "EXPLAIN SELECT id FROM (SELECT id FROM products) AS d",
        "INSERT INTO products (id) VALUES ('bad') ON CONFLICT DO NOTHING",
        "INSERT INTO products (id) VALUES ('bad') ON CONFLICT (name) DO NOTHING",
        "SELECT SUM(price) OVER (ORDER BY id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM products",
        "SELECT name FROM products GROUP BY supplier_id",
        "SELECT id FROM products p JOIN suppliers s ON p.supplier_id=s.id",
        "INSERT INTO products (id) VALUES ('bad') RETURNING UPPER(id)",
        "UPDATE products SET price=1 LIMIT 1",
        "CREATE TABLE ignored (id INTEGER PRIMARY KEY, n INTEGER DEFAULT 3)",
        "CREATE TABLE ignored (id INTEGER PRIMARY KEY) AS SELECT 1",
        "SELECT 1; SELECT 2",
        "SELECT ? + $1",
    ] {
        let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
        assert!(
            execute(&mut tx, sql, &[Value::Int(1)]).is_err(),
            "must reject {sql}"
        );
    }
}

#[test]
fn explain_does_not_execute_or_disclose_record_values() {
    let (_directory, database) = database();
    fixtures(&database);
    let result = run(
        &database,
        "EXPLAIN SELECT name FROM products WHERE price > 10 ORDER BY name LIMIT 5",
        &[],
    );
    let Value::Text(plan) = &result.rows[0][0] else {
        panic!("text plan");
    };
    assert!(plan.contains("transaction snapshot"));
    assert!(!plan.contains("Cotton"));
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, "EXPLAIN ANALYZE SELECT * FROM products", &[]).is_err());
}

#[test]
fn expression_compiler_preserves_parameter_indices_and_rejects_unknown_names() {
    let expression = crate::compile_expression("x + $1", &["x".into()], 1).unwrap();
    assert!(matches!(expression, db_core::Expr::Binary { .. }));
    assert!(crate::compile_expression("unknown + 1", &["x".into()], 0).is_err());
    assert!(crate::compile_expression("x GROUP BY x", &["x".into()], 0).is_err());
    assert!(crate::compile_expression("DISTINCT x", &["x".into()], 0).is_err());
}

#[test]
fn named_json_schema_versions_are_pinned_in_typed_tables() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE JSON SCHEMA attributes VERSION 1 AS '{\"type\":\"object\",\"required\":[\"gsm\"],\"properties\":{\"gsm\":{\"type\":\"integer\",\"minimum\":50,\"maximum\":600}},\"additionalProperties\":false}'",
        &[],
    );
    run(
        &database,
        "CREATE TABLE textiles (id TEXT PRIMARY KEY, attributes JSON<attributes@1> NOT NULL)",
        &[],
    );
    run(
        &database,
        "CREATE INDEX textile_gsm ON textiles (JSON_VALUE(attributes, '$.gsm' RETURNING INTEGER))",
        &[],
    );
    run(
        &database,
        "INSERT INTO textiles VALUES ('valid', JSON '{\"gsm\":180}')",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(
        execute(
            &mut tx,
            "INSERT INTO textiles VALUES ('invalid', JSON '{\"gsm\":\"180\"}')",
            &[]
        )
        .is_err()
    );
    run(
        &database,
        "CREATE JSON SCHEMA attributes VERSION 2 AS '{\"type\":\"object\",\"required\":[\"gsm\"],\"properties\":{\"gsm\":{\"type\":\"integer\",\"minimum\":300}},\"additionalProperties\":false}'",
        &[],
    );
    assert_eq!(
        run(
            &database,
            "SELECT JSON_VALUE(attributes, '$.gsm') AS gsm FROM textiles",
            &[]
        )
        .rows,
        vec![vec![Value::Int(180)]]
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert_eq!(
        tx.lookup_index("textiles", "textile_gsm", &vec![Value::Int(180)])
            .unwrap()
            .rows
            .len(),
        1
    );
}

#[test]
fn sql_fulltext_and_edge_definitions_use_native_indexes_and_integrity() {
    let (_directory, database) = database();
    fixtures(&database);
    run(
        &database,
        "CREATE FULLTEXT INDEX product_text ON products (name WEIGHT 2) WITH (ANALYZER = 'unicode_v1')",
        &[],
    );
    run(
        &database,
        "CREATE EDGE TYPE supplies (id TEXT PRIMARY KEY, supplier TEXT NOT NULL, product TEXT NOT NULL) FROM suppliers(supplier) TO products(product)",
        &[],
    );
    run(
        &database,
        "INSERT INTO supplies VALUES ('e1', 's1', 'p1')",
        &[],
    );
    assert_eq!(run(&database, "SELECT p.id AS id FROM products p WHERE SEARCH_MATCH('products', 'product_text', p.id, 'cotton') AND GRAPH_EXISTS('supplies', 's1', p.id, 1)", &[]).rows, vec![vec![Value::Text("p1".into())]]);
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "INSERT INTO supplies VALUES ('bad', 'missing', 'p1')",
            &[]
        )
        .unwrap_err(),
        Error::Constraint
    );
}

#[test]
fn core_sql_and_legacy_language_preserve_routine_sources_and_execution_after_reopen() {
    let (directory, database) = database();
    let languages = ["CORE_SQL", "core_sql", "KERNEL_SQL", "kernel_sql"];
    let sources: Vec<_> = languages
        .iter()
        .enumerate()
        .map(|(index, language)| {
            format!(
                "CREATE FUNCTION answer_{index}(input INTEGER) RETURNS INTEGER LANGUAGE {language} AS 'BEGIN RETURN input + 1; END'"
            )
        })
        .collect();
    for source in &sources {
        run(&database, source, &[]);
    }
    drop(database);
    let database = Database::open(directory.path(), [17; 32]).unwrap();
    for (index, source) in sources.iter().enumerate() {
        let name = format!("answer_{index}");
        let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
        assert_eq!(tx.admin_catalog().unwrap().routine_sources[&name], *source);
        // The saved spelling remains valid when Studio edits and resubmits it.
        execute(&mut tx, source, &[]).unwrap();
        assert_eq!(
            execute(&mut tx, &format!("SELECT {name}(41)"), &[])
                .unwrap()
                .rows,
            vec![vec![Value::Int(42)]]
        );
        assert!(execute(&mut tx, &format!("SELECT {name}('wrong')"), &[]).is_err());
    }
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx,
        "CREATE FUNCTION unsupported() RETURNS INTEGER LANGUAGE OTHER_SQL AS 'BEGIN RETURN 1; END'",
        &[],
    ).is_err());
    assert!(
        tx.admin_catalog()
            .unwrap()
            .routines
            .iter()
            .all(|routine| routine.name != "unsupported")
    );
}

#[test]
fn typed_functions_compile_locals_conditions_and_return_values() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE FUNCTION price_with_fee(price INTEGER, fee INTEGER) RETURNS INTEGER LANGUAGE CORE_SQL AS $$ BEGIN LET result = price + fee; IF result > 100 THEN SET result = 100; ELSE SET result = result + 1; END IF; RETURN result; END $$",
        &[],
    );
    assert_eq!(
        run(&database, "SELECT price_with_fee(10, 2) AS price", &[]).rows,
        vec![vec![Value::Int(13)]]
    );
    assert_eq!(
        run(&database, "CALL price_with_fee(90, 20)", &[]).rows,
        vec![vec![Value::Int(100)]]
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, "CALL price_with_fee('wrong', 1)", &[]).is_err());
}

#[test]
fn publication_procedure_trigger_edge_and_outbox_commit_together() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE suppliers (id TEXT PRIMARY KEY)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE products (id TEXT PRIMARY KEY, attributes JSON NOT NULL)",
        &[],
    );
    run(
        &database,
        "CREATE EDGE TYPE supplies (id TEXT PRIMARY KEY, supplier TEXT NOT NULL, product TEXT NOT NULL) FROM suppliers(supplier) TO products(product)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE outbox (id TEXT PRIMARY KEY, product TEXT NOT NULL)",
        &[],
    );
    run(&database, "INSERT INTO suppliers VALUES ('s1')", &[]);
    run(
        &database,
        "CREATE FUNCTION check_gsm() RETURNS TRIGGER LANGUAGE CORE_SQL AS $$ BEGIN IF JSON_VALUE(NEW.attributes, '$.gsm') < 80 THEN RAISE 'application_validation'; END IF; RETURN NEW; END $$",
        &[],
    );
    run(
        &database,
        "CREATE TRIGGER check_product BEFORE INSERT OR UPDATE ON products FOR EACH ROW ORDER 10 EXECUTE FUNCTION check_gsm()",
        &[],
    );
    run(
        &database,
        "CREATE PROCEDURE publish_product(product_id TEXT, supplier_id TEXT, attributes JSON) LANGUAGE CORE_SQL AS $$ BEGIN INSERT INTO products VALUES (product_id, attributes); INSERT INTO supplies VALUES (product_id, supplier_id, product_id); INSERT INTO outbox VALUES (product_id, product_id); END $$",
        &[],
    );
    run(
        &database,
        "CALL publish_product($1, $2, $3)",
        &[
            Value::Text("p1".into()),
            Value::Text("s1".into()),
            Value::Json(serde_json::json!({"gsm":180})),
        ],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(
        execute(
            &mut tx,
            "CALL publish_product($1, $2, $3)",
            &[
                Value::Text("bad".into()),
                Value::Text("s1".into()),
                Value::Json(serde_json::json!({"gsm":60}))
            ]
        )
        .is_err()
    );
    tx.rollback().unwrap();
    assert_eq!(
        run(&database, "SELECT COUNT(*) AS n FROM products", &[]).rows,
        vec![vec![Value::Int(1)]]
    );
    assert_eq!(
        run(&database, "SELECT COUNT(*) AS n FROM supplies", &[]).rows,
        vec![vec![Value::Int(1)]]
    );
    assert_eq!(
        run(&database, "SELECT COUNT(*) AS n FROM outbox", &[]).rows,
        vec![vec![Value::Int(1)]]
    );
}

#[test]
fn procedural_empty_volatile_loop_blocks_later_durable_effects() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY)",
        &[],
    );
    // A separate memory-only source keeps catalog DDL durable and payload writes volatile.
    run(
        &database,
        "CREATE TABLE volatile_rows (id TEXT PRIMARY KEY) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(
        &database,
        "CREATE PROCEDURE unsafe_copy() LANGUAGE CORE_SQL AS $$ BEGIN FOR row IN volatile_rows LOOP LET observed = row.id; END LOOP; INSERT INTO sessions VALUES ('leak'); END $$",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(&mut tx, "CALL unsafe_copy()", &[]).unwrap_err(),
        Error::VolatilePersistence
    );
}

#[test]
fn procedural_update_uses_snapshot_rows_and_target_constraints() {
    let (_directory, database) = database();
    fixtures(&database);
    run(
        &database,
        "CREATE PROCEDURE raise_prices(amount INTEGER) LANGUAGE CORE_SQL AS $$ BEGIN UPDATE products SET price = price + amount WHERE supplier_id = 's1'; END $$",
        &[],
    );
    run(&database, "CALL raise_prices(5)", &[]);
    assert_eq!(
        run(&database, "SELECT price FROM products ORDER BY id", &[]).rows,
        vec![
            vec![Value::Int(15)],
            vec![Value::Int(25)],
            vec![Value::Int(30)]
        ]
    );
    run(
        &database,
        "CREATE PROCEDURE discard_expensive(cutoff INTEGER) LANGUAGE CORE_SQL AS $$ BEGIN DELETE FROM products WHERE price > cutoff; END $$",
        &[],
    );
    run(&database, "CALL discard_expensive(20)", &[]);
    assert_eq!(
        run(&database, "SELECT id FROM products", &[]).rows,
        vec![vec![Value::Text("p1".into())]]
    );
}

#[test]
fn scalar_boolean_predicates_and_aggregate_types_are_checked() {
    let (_directory, database) = database();
    assert_eq!(run(&database, "SELECT NULL IS TRUE AS a, NULL IS FALSE AS b, NULL IS NOT TRUE AS c, NULL IS NOT FALSE AS d", &[]).rows,
        vec![vec![Value::Bool(false), Value::Bool(false), Value::Bool(true), Value::Bool(true)]]);
    run(&database, "CREATE TABLE texts (id TEXT PRIMARY KEY)", &[]);
    run(&database, "INSERT INTO texts VALUES ('value')", &[]);
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, "SELECT SUM(id) AS invalid FROM texts", &[]).is_err());
}

#[test]
fn primary_key_updates_fail_without_creating_a_second_row() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE products (id TEXT PRIMARY KEY, name TEXT NOT NULL)",
        &[],
    );
    run(
        &database,
        "INSERT INTO products VALUES ('original', 'name')",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(
            &mut tx,
            "UPDATE products SET id = 'replacement' WHERE id = 'original'",
            &[]
        ),
        Err(Error::Unsupported(_))
    ));
    tx.rollback().unwrap();
    assert_eq!(
        run(&database, "SELECT id FROM products", &[]).rows,
        vec![vec![Value::Text("original".into())]]
    );
}

#[test]
fn typed_json_literals_and_named_schema_definitions_reject_duplicate_keys() {
    let (_directory, database) = database();
    for sql in [
        "SELECT JSON '{\"x\":1,\"x\":2}'",
        "CREATE JSON SCHEMA duplicate VERSION 1 AS '{\"type\":\"object\",\"type\":\"array\"}'",
    ] {
        let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
        assert!(execute(&mut tx, sql, &[]).is_err());
    }
}

#[test]
fn named_enums_and_pure_domains_validate_columns_arrays_and_routine_parameters() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TYPE material AS ENUM ('Cotton', 'Polyester')",
        &[],
    );
    run(
        &database,
        "CREATE DOMAIN gsm AS INTEGER CHECK (VALUE >= 50 AND VALUE <= 600)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE textiles (id TEXT PRIMARY KEY, material material NOT NULL, weight gsm NOT NULL, options material[])",
        &[],
    );
    run(
        &database,
        "INSERT INTO textiles VALUES ($1, $2, $3, $4)",
        &[
            Value::Text("valid".into()),
            Value::Text("Cotton".into()),
            Value::Int(180),
            Value::Array(vec![
                Value::Text("Cotton".into()),
                Value::Text("Polyester".into()),
            ]),
        ],
    );
    for sql in [
        "INSERT INTO textiles VALUES ('bad_weight', 'Cotton', 10, NULL)",
        "INSERT INTO textiles VALUES ('bad_material', 'Wool', 180, NULL)",
    ] {
        let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
        assert!(execute(&mut tx, sql, &[]).is_err());
    }
    run(
        &database,
        "CREATE FUNCTION check_weight(weight gsm) RETURNS gsm LANGUAGE CORE_SQL AS $$ BEGIN RETURN weight; END $$",
        &[],
    );
    assert_eq!(
        run(&database, "CALL check_weight(200)", &[]).rows,
        vec![vec![Value::Int(200)]]
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, "CALL check_weight(10)", &[]).is_err());
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(
        execute(
            &mut tx,
            "CREATE DOMAIN unsafe_domain AS INTEGER CHECK (CURRENT_TENANT_ID() = 'catalog')",
            &[]
        )
        .is_err()
    );
    assert_eq!(
        run(&database, "SELECT weight FROM textiles", &[]).rows,
        vec![vec![Value::Int(180)]]
    );
}

#[test]
fn guessing_an_unchanged_hidden_value_is_always_denied() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE secrets (id TEXT PRIMARY KEY, public TEXT, secret TEXT)",
        &[],
    );
    run(
        &database,
        "INSERT INTO secrets VALUES ('a', 'visible', 'private')",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    tx.grant(
        "editor",
        "catalog",
        "secrets",
        AccessPolicy {
            read: true,
            write: true,
            denied_fields: ["secret".into()].into_iter().collect(),
            ..AccessPolicy::default()
        },
    )
    .unwrap();
    tx.commit("hidden-write-grant").unwrap();
    for guess in ["private", "wrong"] {
        let mut tx = database
            .begin(&database.session("editor", "catalog"))
            .unwrap();
        assert_eq!(
            execute(
                &mut tx,
                "UPDATE secrets SET secret = $1 WHERE id = 'a'",
                &[Value::Text(guess.into())]
            )
            .unwrap_err(),
            Error::Denied
        );
    }
}

#[test]
fn correlated_json_array_expansion_composes_with_joins_filters_and_aggregates() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE suppliers (id TEXT PRIMARY KEY, name TEXT NOT NULL, verified BOOLEAN NOT NULL)",
        &[],
    );
    run(
        &database,
        "INSERT INTO suppliers VALUES ('s1', 'Alpha', true), ('s2', 'Beta', false)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE products (id TEXT PRIMARY KEY, supplier_id TEXT NOT NULL, attributes JSON NOT NULL)",
        &[],
    );
    run(
        &database,
        "INSERT INTO products VALUES ('p1', 's1', JSON '{\"colors\":[\"red\",\"blue\"]}'), ('p2', 's1', JSON '{\"colors\":[\"blue\"]}'), ('p3', 's2', JSON '{\"colors\":[\"red\"]}')",
        &[],
    );
    let result = run(
        &database,
        "SELECT s.name AS supplier, COUNT(*) AS count FROM products p JOIN suppliers s ON p.supplier_id = s.id CROSS JOIN UNNEST(JSON_EXPAND(p.attributes, '$.colors')) AS item(value) WHERE s.verified = true AND JSON_VALUE(item.value, '$') IN ('red', 'blue') GROUP BY s.name ORDER BY supplier",
        &[],
    );
    assert_eq!(
        result.rows,
        vec![vec![Value::Text("Alpha".into()), Value::Int(3)]]
    );
    let colors = run(
        &database,
        "SELECT JSON_VALUE(item.value, '$') AS color, COUNT(*) AS count FROM products p JOIN suppliers s ON p.supplier_id = s.id CROSS JOIN UNNEST(JSON_EXPAND(p.attributes, '$.colors')) AS item(value) WHERE s.verified = true GROUP BY JSON_VALUE(item.value, '$') HAVING COUNT(*) >= 1 ORDER BY color",
        &[],
    );
    assert_eq!(
        colors.rows,
        vec![
            vec![Value::Text("blue".into()), Value::Int(2)],
            vec![Value::Text("red".into()), Value::Int(1)]
        ]
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, "SELECT item.value FROM products p CROSS JOIN UNNEST(JSON_EXPAND(p.attributes, '$.colors')) AS item(value) GROUP BY JSON_VALUE(item.value, '$')", &[]).is_err());
}

#[test]
fn unnest_preserves_element_order_and_one_based_ordinality() {
    let (_directory, database) = database();
    let result = run(
        &database,
        "SELECT item.value AS value, item.position AS position FROM UNNEST($1) WITH ORDINALITY AS item(value, position)",
        &[Value::Array(vec![
            Value::Int(7),
            Value::Int(3),
            Value::Int(7),
        ])],
    );
    assert_eq!(
        result.rows,
        vec![
            vec![Value::Int(7), Value::Int(1)],
            vec![Value::Int(3), Value::Int(2)],
            vec![Value::Int(7), Value::Int(3)]
        ]
    );
    let filtered = run(
        &database,
        "SELECT item.position AS position FROM UNNEST($1) WITH ORDINALITY AS item(value, position) WHERE item.value = 7 ORDER BY position DESC",
        &[Value::Array(vec![
            Value::Int(7),
            Value::Int(3),
            Value::Int(7),
        ])],
    );
    assert_eq!(
        filtered.rows,
        vec![vec![Value::Int(3)], vec![Value::Int(1)]]
    );
}

#[test]
fn left_array_expansion_keeps_empty_missing_and_null_arrays() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE documents (id TEXT PRIMARY KEY, attributes JSON)",
        &[],
    );
    run(
        &database,
        "INSERT INTO documents VALUES ('empty', JSON '{\"values\":[]}'), ('missing', JSON '{}'), ('null', JSON '{\"values\":null}'), ('sql_null', NULL), ('values', JSON '{\"values\":[1,2]}')",
        &[],
    );
    let result = run(
        &database,
        "SELECT d.id AS id, COUNT(item.value) AS count FROM documents d LEFT JOIN UNNEST(JSON_EXPAND(d.attributes, '$.values')) AS item(value) ON true GROUP BY d.id ORDER BY id",
        &[],
    );
    assert_eq!(
        result.rows,
        vec![
            vec![Value::Text("empty".into()), Value::Int(0)],
            vec![Value::Text("missing".into()), Value::Int(0)],
            vec![Value::Text("null".into()), Value::Int(0)],
            vec![Value::Text("sql_null".into()), Value::Int(0)],
            vec![Value::Text("values".into()), Value::Int(2)]
        ]
    );
}

#[test]
fn empty_volatile_array_membership_cannot_be_laundered_through_count() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE archived (id TEXT PRIMARY KEY, value INTEGER)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let empty = Datum::derived(Value::Array(Vec::new()), [Provenance::Volatile]);
    let result = execute_labeled(
        &mut tx,
        "SELECT COUNT(*) AS count FROM UNNEST($1) AS item(value)",
        &[empty],
    )
    .unwrap();
    assert_eq!(result.relation.provenance, Provenance::Volatile);
    let count = result.relation.rows[0].fields["count"].clone();
    assert_eq!(count.value(), &Value::Int(0));
    assert_eq!(count.provenance(), Provenance::Volatile);
    assert_eq!(
        execute_labeled(
            &mut tx,
            "INSERT INTO archived VALUES ('leak', $1)",
            &[count]
        )
        .unwrap_err(),
        Error::VolatilePersistence
    );
}

#[test]
fn empty_memory_array_controls_the_whole_existing_call_scope() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, values JSON NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(
        &database,
        "INSERT INTO sessions VALUES ('s', JSON '[]')",
        &[],
    );
    run(
        &database,
        "CREATE TABLE archived (id TEXT PRIMARY KEY)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let result = tx.statement(|tx| {
        crate::execute_in_scope(tx, "SELECT COUNT(*) AS count FROM sessions s CROSS JOIN UNNEST(JSON_EXPAND(s.values)) AS item(value)", &[])?;
        crate::execute_in_scope(tx, "INSERT INTO archived VALUES ('leak')", &[])
    });
    assert_eq!(result.unwrap_err(), Error::VolatilePersistence);
}

#[test]
fn array_expansion_binds_field_permissions_before_reading_empty_tables() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE documents (id TEXT PRIMARY KEY, secret JSON)",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    tx.grant(
        "reader",
        "catalog",
        "documents",
        AccessPolicy {
            read: true,
            denied_fields: ["secret".into()].into_iter().collect(),
            ..AccessPolicy::default()
        },
    )
    .unwrap();
    tx.commit("array-field-grant").unwrap();
    let mut tx = database
        .begin(&database.session("reader", "catalog"))
        .unwrap();
    assert_eq!(execute(&mut tx, "SELECT COUNT(*) AS count FROM documents d CROSS JOIN UNNEST(JSON_EXPAND(d.secret)) AS item(value)", &[]).unwrap_err(), Error::Denied);
}

#[test]
fn array_expansion_is_bounded_and_rejects_unsupported_forms() {
    let (_directory, database) = database();
    let limited = database.clone().with_limits(db_core::Limits {
        rows: 2,
        ..db_core::Limits::default()
    });
    let mut tx = limited.begin(&limited.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(
            &mut tx,
            "SELECT item.value AS value FROM UNNEST($1) AS item(value)",
            &[Value::Array(vec![
                Value::Int(1),
                Value::Int(2),
                Value::Int(3)
            ])]
        ),
        Err(Error::ResourceLimit(_))
    ));
    for sql in [
        "SELECT * FROM UNNEST($1, $2) AS item(value)",
        "SELECT * FROM UNNEST($1)",
        "SELECT * FROM UNNEST($1) WITH OFFSET AS position",
        "SELECT * FROM UNNEST($1) AS item(value, extra)",
    ] {
        let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
        assert!(
            execute(
                &mut tx,
                sql,
                &[Value::Array(Vec::new()), Value::Array(Vec::new())]
            )
            .is_err()
        );
    }
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    tx.cancel();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT * FROM UNNEST($1) AS item(value)",
            &[Value::Array(Vec::new())]
        )
        .unwrap_err(),
        Error::Cancelled
    );
}

#[test]
fn in_list_lowering_is_balanced_and_bounded() {
    let (_directory, database) = database();
    let values = (0..1024)
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        run(
            &database,
            &format!("SELECT 1000 IN ({values}) AS found, 1000 NOT IN ({values}) AS missing"),
            &[]
        )
        .rows,
        vec![vec![Value::Bool(true), Value::Bool(false)]]
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let too_many = format!("SELECT 1000 IN ({values},1024) AS found");
    assert!(matches!(
        execute(&mut tx, &too_many, &[]),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn false_volatile_join_conditions_keep_absence_provenance() {
    let (_directory, database) = database();
    run(&database, "CREATE TABLE a (id TEXT PRIMARY KEY)", &[]);
    run(&database, "CREATE TABLE b (id TEXT PRIMARY KEY)", &[]);
    run(
        &database,
        "CREATE TABLE transient (id TEXT PRIMARY KEY, text TEXT) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(
        &database,
        "CREATE FULLTEXT INDEX transient_text ON transient (text)",
        &[],
    );
    run(&database, "INSERT INTO a VALUES ('a')", &[]);
    run(&database, "INSERT INTO b VALUES ('b')", &[]);
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    let result = execute_labeled(&mut tx, "SELECT COUNT(*) AS count FROM a JOIN b ON SEARCH_MATCH('transient', 'transient_text', 'missing', 'needle')", &[]).unwrap();
    assert_eq!(
        result.relation.rows[0].fields["count"].value(),
        &Value::Int(0)
    );
    assert_eq!(
        result.relation.rows[0].fields["count"].provenance(),
        Provenance::Volatile
    );
}

#[test]
fn exact_numeric_sort_preserves_order_without_coefficient_overflow() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE sort_values (id INTEGER PRIMARY KEY, value JSON NOT NULL)",
        &[],
    );
    run(
        &database,
        "INSERT INTO sort_values VALUES (1, JSON '{\"n\":0}'), (2, JSON '{\"n\":0.00000000000000000000000000000000000001}'), (3, JSON '{\"n\":9223372036854775807}')",
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT id FROM sort_values ORDER BY JSON_VALUE(value, '$.n') DESC",
            &[]
        )
        .unwrap()
        .rows,
        vec![
            vec![Value::Int(3)],
            vec![Value::Int(2)],
            vec![Value::Int(1)]
        ]
    );
    tx.rollback().unwrap();
    assert_eq!(
        run(&database, "SELECT id FROM sort_values ORDER BY id", &[]).rows,
        vec![
            vec![Value::Int(1)],
            vec![Value::Int(2)],
            vec![Value::Int(3)]
        ]
    );
}

#[test]
fn json_literal_preserves_reserved_object_keys() {
    let (_directory, database) = database();
    let result = run(
        &database,
        r#"SELECT JSON '{"$serde_json::private::Number":"1"}' AS object"#,
        &[],
    );
    let Value::Json(value) = &result.rows[0][0] else {
        panic!("JSON literal changed type");
    };
    let object = value.as_object().expect("JSON object became a number");
    assert_eq!(object.len(), 1);
    assert_eq!(object["$serde_json::private::Number"].as_str(), Some("1"));
}

#[test]
fn incompatible_sort_values_return_an_error_without_changing_records() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE mixed_sort (id INTEGER PRIMARY KEY, value JSON NOT NULL)",
        &[],
    );
    run(
        &database,
        r#"INSERT INTO mixed_sort VALUES (1, JSON '{"n":1}'), (2, JSON '{"n":"text"}')"#,
        &[],
    );
    let mut tx = database.begin(&database.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(
            &mut tx,
            "SELECT id FROM mixed_sort ORDER BY JSON_VALUE(value, '$.n')",
            &[]
        ),
        Err(Error::Validation(_))
    ));
    assert!(!tx.has_writes());
    tx.rollback().unwrap();
    assert_eq!(
        run(&database, "SELECT COUNT(*) FROM mixed_sort", &[]).rows,
        vec![vec![Value::Int(2)]]
    );
}

#[test]
fn drop_statements_use_core_drop_paths_and_reject_dependents() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE items (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(&db, "CREATE INDEX items_n ON items (n)", &[]);
    run(
        &db,
        "CREATE FUNCTION keep_row() RETURNS TRIGGER LANGUAGE CORE_SQL AS $$ BEGIN RETURN NEW; END $$",
        &[],
    );
    run(
        &db,
        "CREATE TRIGGER keep_items BEFORE INSERT ON items FOR EACH ROW ORDER 1 EXECUTE FUNCTION keep_row()",
        &[],
    );
    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    // Unqualified, multi-object and IF EXISTS forms stay explicit rejections.
    assert!(matches!(fails("DROP INDEX items_n"), Error::Unsupported(_)));
    assert!(matches!(
        fails("DROP INDEX IF EXISTS items_n ON items"),
        Error::Unsupported(_)
    ));
    // A table with an index and a trigger needs an explicit CASCADE.
    assert!(matches!(fails("DROP TABLE items"), Error::Validation(_)));
    assert_eq!(fails("DROP INDEX missing ON items"), Error::NotFound);
    // A routine still used by a trigger cannot be dropped without CASCADE.
    assert_eq!(fails("DROP FUNCTION keep_row"), Error::Constraint);

    run(&db, "DROP INDEX items_n ON items", &[]);
    run(&db, "DROP TRIGGER keep_items", &[]);
    run(&db, "DROP FUNCTION keep_row", &[]);
    let tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(tx.table("items").unwrap().indexes.is_empty());
    assert_eq!(fails("DROP TRIGGER keep_items"), Error::NotFound);
    assert_eq!(fails("DROP FUNCTION keep_row"), Error::NotFound);
    tx.rollback().unwrap();
    run(&db, "INSERT INTO items VALUES (1, 1)", &[]);
    db.check_integrity().unwrap();
}

#[test]
fn returning_reads_written_rows_through_authorized_reads() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT, secret TEXT)",
        &[],
    );
    let inserted = run(
        &db,
        "INSERT INTO notes VALUES ('a', 'one', 's1'), ('b', 'two', 's2') RETURNING id, body",
        &[],
    );
    assert_eq!(inserted.columns, ["id", "body"]);
    assert_eq!(inserted.affected, 2);
    assert_eq!(
        inserted.rows,
        vec![
            vec![Value::Text("a".into()), Value::Text("one".into())],
            vec![Value::Text("b".into()), Value::Text("two".into())],
        ]
    );
    let updated = run(
        &db,
        "UPDATE notes SET body = 'changed' WHERE id = 'a' RETURNING *",
        &[],
    );
    assert_eq!(updated.columns, ["id", "body", "secret"]);
    assert_eq!(
        updated.rows,
        vec![vec![
            Value::Text("a".into()),
            Value::Text("changed".into()),
            Value::Text("s1".into()),
        ]]
    );
    let deleted = run(&db, "DELETE FROM notes WHERE id = 'b' RETURNING body", &[]);
    assert_eq!(deleted.rows, vec![vec![Value::Text("two".into())]]);
    assert_eq!(
        run(&db, "DELETE FROM notes WHERE id = 'b' RETURNING body", &[]).rows,
        Vec::<Vec<Value>>::new()
    );

    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    for (principal, read) in [("editor", true), ("writer", false)] {
        admin
            .grant(
                principal,
                "catalog",
                "notes",
                AccessPolicy {
                    read,
                    write: true,
                    constraint_probe: true,
                    denied_fields: ["secret".into()].into_iter().collect(),
                    ..AccessPolicy::default()
                },
            )
            .unwrap();
    }
    admin.commit("returning-grants").unwrap();
    let attempt = |principal: &str, sql: &str| {
        let mut tx = db.begin(&db.session(principal, "catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result
    };
    // RETURNING cannot reveal a denied field, by name or through `*`.
    for sql in [
        "UPDATE notes SET body = 'x' WHERE id = 'a' RETURNING secret",
        "UPDATE notes SET body = 'x' WHERE id = 'a' RETURNING *",
        "INSERT INTO notes (id, body) VALUES ('c', 'three') RETURNING *",
    ] {
        assert_eq!(attempt("editor", sql).unwrap_err(), Error::Denied, "{sql}");
    }
    assert_eq!(
        attempt(
            "editor",
            "UPDATE notes SET body = 'x' WHERE id = 'a' RETURNING id, body"
        )
        .unwrap()
        .rows,
        vec![vec![Value::Text("a".into()), Value::Text("x".into())]]
    );
    // Write-only authority cannot use RETURNING as a read.
    assert_eq!(
        attempt(
            "writer",
            "INSERT INTO notes (id, body) VALUES ('d', 'four') RETURNING id"
        )
        .unwrap_err(),
        Error::Denied
    );
    assert!(matches!(
        attempt(
            "editor",
            "UPDATE notes SET body = 'x' RETURNING UPPER(body)"
        )
        .unwrap_err(),
        Error::Unsupported(_)
    ));
    // Failed statements above wrote nothing.
    assert_eq!(
        run(&db, "SELECT id, body FROM notes ORDER BY id", &[]).rows,
        vec![vec![Value::Text("a".into()), Value::Text("changed".into())]]
    );
}

fn ints(result: crate::QueryResult) -> Vec<Vec<i64>> {
    result
        .rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|value| match value {
                    Value::Int(n) => n,
                    other => panic!("expected integer, got {other:?}"),
                })
                .collect()
        })
        .collect()
}

#[test]
fn ctes_derived_tables_and_set_operations_match_hand_computed_results() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE a (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE b (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO a VALUES (1, 10), (2, 20), (3, 20), (4, NULL)",
        &[],
    );
    run(&db, "INSERT INTO b VALUES (1, 20), (2, 30), (3, NULL)", &[]);
    let sorted = |sql: &str| {
        ints(run(
            &db,
            &format!("SELECT n FROM ({sql}) AS s WHERE n IS NOT NULL ORDER BY n"),
            &[],
        ))
    };
    assert_eq!(
        sorted("SELECT n FROM a UNION ALL SELECT n FROM b"),
        [[10], [20], [20], [20], [30]]
    );
    assert_eq!(
        sorted("SELECT n FROM a UNION SELECT n FROM b"),
        [[10], [20], [30]]
    );
    assert_eq!(sorted("SELECT n FROM a INTERSECT SELECT n FROM b"), [[20]]);
    assert_eq!(sorted("SELECT n FROM a EXCEPT SELECT n FROM b"), [[10]]);
    // Set operations treat NULLs as one value: a UNION b holds exactly one NULL.
    assert_eq!(
        ints(run(
            &db,
            "SELECT COUNT(*) AS c FROM (SELECT n FROM a UNION SELECT n FROM b) AS s WHERE n IS NULL",
            &[]
        )),
        [[1]]
    );
    // Left-associative chaining and parenthesized operands.
    assert_eq!(
        sorted("SELECT n FROM a UNION SELECT n FROM b EXCEPT SELECT n FROM b"),
        [[10]]
    );
    assert_eq!(
        sorted("SELECT n FROM a UNION (SELECT n FROM b EXCEPT SELECT n FROM b)"),
        [[10], [20]]
    );
    // A CTE is visible to later CTEs, nested queries and joins; it shadows no table here.
    assert_eq!(
        ints(run(
            &db,
            "WITH big AS (SELECT id, n FROM a WHERE n >= 20), \
             both AS (SELECT big.id AS id, b.n AS bn FROM big JOIN b ON big.n = b.n) \
             SELECT id, bn FROM both ORDER BY id",
            &[]
        )),
        [[2, 20], [3, 20]]
    );
    assert_eq!(
        ints(run(
            &db,
            "WITH t AS (SELECT n FROM a WHERE id = $1) \
             SELECT a.id AS id FROM a JOIN (SELECT n FROM t) AS d ON a.n = d.n ORDER BY id",
            &[Value::Int(2)]
        )),
        [[2], [3]]
    );
    // Grouping over a derived relation, and a derived relation as a LEFT JOIN side.
    assert_eq!(
        ints(run(
            &db,
            "SELECT n, COUNT(*) AS c FROM (SELECT n FROM a UNION ALL SELECT n FROM b) AS s \
             WHERE n IS NOT NULL GROUP BY n ORDER BY n",
            &[]
        )),
        [[10, 1], [20, 3], [30, 1]]
    );
    assert_eq!(
        ints(run(
            &db,
            "SELECT a.id AS id FROM a LEFT JOIN (SELECT n FROM b) AS d ON a.n = d.n \
             WHERE d.n IS NULL ORDER BY id",
            &[]
        )),
        [[1], [4]]
    );
    // INSERT from a set operation and from a CTE.
    run(
        &db,
        "CREATE TABLE c (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    assert_eq!(
        run(
            &db,
            "INSERT INTO c SELECT id, n FROM a WHERE id = 1 UNION SELECT id + 10, n FROM b WHERE id = 2",
            &[]
        )
        .affected,
        2
    );
    assert_eq!(
        ints(run(&db, "SELECT id, n FROM c ORDER BY id", &[])),
        [[1, 10], [12, 30]]
    );
}

#[test]
fn derived_relations_keep_authorization_and_volatile_provenance() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE secrets (id TEXT PRIMARY KEY, public TEXT, secret TEXT)",
        &[],
    );
    run(&db, "INSERT INTO secrets VALUES ('a', 'p', 's')", &[]);
    run(&db, "CREATE TABLE open (id TEXT PRIMARY KEY)", &[]);
    run(&db, "INSERT INTO open VALUES ('a')", &[]);
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "secrets",
            AccessPolicy {
                read: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("derived-grants").unwrap();
    let attempt = |principal: &str, sql: &str| {
        let mut tx = db.begin(&db.session(principal, "catalog")).unwrap();
        let result = crate::execute_labeled(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result
    };
    // Wrapping a denied field or an ungranted table in a subquery, CTE or set operation
    // reaches the same denial as the direct query.
    for sql in [
        "SELECT secret FROM (SELECT secret FROM secrets) AS d",
        "SELECT * FROM (SELECT * FROM secrets) AS d",
        "WITH w AS (SELECT secret FROM secrets) SELECT secret FROM w",
        "SELECT id FROM secrets UNION SELECT secret FROM secrets",
        "SELECT id FROM (SELECT id FROM open) AS d",
        "SELECT id FROM secrets EXCEPT SELECT id FROM open",
    ] {
        assert_eq!(attempt("reader", sql).unwrap_err(), Error::Denied, "{sql}");
    }
    assert_eq!(
        attempt(
            "reader",
            "SELECT public FROM (SELECT public FROM secrets) AS d"
        )
        .unwrap()
        .relation
        .rows
        .len(),
        1
    );

    // Volatile labels survive materialization through every new construct.
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    tx.create_table(db_core::Table::new(
        "sessions",
        vec![db_core::Column {
            name: "id".into(),
            data_type: db_core::DataType::Text,
            nullable: false,
        }],
        vec!["id".into()],
        db_core::StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    tx.commit("derived-volatile-schema").unwrap();
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    tx.insert(
        "sessions",
        db_core::Row::from([("id".into(), Value::Text("v".into()))]),
    )
    .unwrap();
    for sql in [
        "SELECT id FROM (SELECT id FROM sessions) AS d",
        "WITH w AS (SELECT id FROM sessions) SELECT id FROM w",
        "SELECT id FROM open UNION ALL SELECT id FROM sessions",
        "SELECT id FROM open EXCEPT SELECT id FROM sessions",
        "SELECT id FROM open INTERSECT SELECT id FROM sessions",
    ] {
        let result = crate::execute_labeled(&mut tx, sql, &[]).unwrap();
        assert_eq!(result.relation.provenance, Provenance::Volatile, "{sql}");
        for row in &result.relation.rows {
            assert_eq!(row.provenance(), Provenance::Volatile, "{sql}");
        }
    }
    // A volatile-derived value cannot be persisted through a derived source.
    for sql in [
        "INSERT INTO open SELECT id FROM (SELECT id FROM sessions) AS d",
        "INSERT INTO open SELECT id FROM open EXCEPT SELECT id FROM sessions",
    ] {
        assert!(crate::execute_labeled(&mut tx, sql, &[]).is_err(), "{sql}");
    }
    tx.rollback().unwrap();
}

#[test]
fn on_conflict_uses_the_primary_key_and_updates_from_excluded() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE stock (id INTEGER PRIMARY KEY, qty INTEGER, note TEXT)",
        &[],
    );
    run(&db, "INSERT INTO stock VALUES (1, 5, 'first')", &[]);
    let nothing = run(
        &db,
        "INSERT INTO stock VALUES (1, 99, 'ignored'), (2, 7, 'second') ON CONFLICT (id) DO NOTHING RETURNING id",
        &[],
    );
    assert_eq!(nothing.affected, 1);
    assert_eq!(nothing.rows, vec![vec![Value::Int(2)]]);
    let upsert = run(
        &db,
        "INSERT INTO stock VALUES (1, 3, 'again'), (3, 1, 'third') \
         ON CONFLICT (id) DO UPDATE SET qty = stock.qty + excluded.qty RETURNING id, qty, note",
        &[],
    );
    assert_eq!(upsert.affected, 2);
    assert_eq!(
        upsert.rows,
        vec![
            vec![Value::Int(1), Value::Int(8), Value::Text("first".into())],
            vec![Value::Int(3), Value::Int(1), Value::Text("third".into())],
        ]
    );
    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    // Without ON CONFLICT a duplicate key is still an error, and the key cannot be reassigned.
    assert!(!matches!(
        fails("INSERT INTO stock VALUES (1, 1, 'dup')"),
        Error::Unsupported(_)
    ));
    assert!(
        execute(
            &mut db.begin(&db.admin_session("catalog")).unwrap(),
            "INSERT INTO stock VALUES (1, 1, 'x') ON CONFLICT (id) DO UPDATE SET id = 9",
            &[]
        )
        .is_err()
    );
    assert!(matches!(
        fails(
            "INSERT INTO stock VALUES (1, 1, 'x') ON CONFLICT (id) DO UPDATE SET qty = 1 WHERE stock.qty > 0"
        ),
        Error::Unsupported(_)
    ));
    assert_eq!(
        ints(run(&db, "SELECT id, qty FROM stock ORDER BY id", &[])),
        [[1, 8], [2, 7], [3, 1]]
    );
    db.check_integrity().unwrap();
}

fn plan(db: &Database, sql: &str, params: &[Value]) -> String {
    match run(db, &format!("EXPLAIN {sql}"), params)
        .rows
        .remove(0)
        .remove(0)
    {
        Value::Text(plan) => plan,
        other => panic!("text plan, got {other:?}"),
    }
}

fn sorted_rows(mut result: crate::QueryResult) -> Vec<String> {
    let mut rows: Vec<_> = result
        .rows
        .drain(..)
        .map(|row| format!("{row:?}"))
        .collect();
    rows.sort();
    rows
}

#[test]
fn index_and_composite_key_lookups_match_reference_scans() {
    let (_directory, db) = database();
    // `plain` has no secondary index, so every query on it is the reference scan.
    for table in ["indexed", "plain"] {
        run(
            &db,
            &format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, n INTEGER, cat TEXT NOT NULL, code TEXT NOT NULL)"
            ),
            &[],
        );
        let values: Vec<_> = (0..300)
            .map(|i| {
                let n = if i % 11 == 0 {
                    "NULL".to_string()
                } else {
                    (i % 7).to_string()
                };
                format!("({i}, {n}, 'c{}', 'code-{i}')", i % 3)
            })
            .collect();
        run(
            &db,
            &format!("INSERT INTO {table} VALUES {}", values.join(", ")),
            &[],
        );
    }
    run(&db, "CREATE INDEX indexed_n ON indexed (n)", &[]);
    run(&db, "CREATE INDEX indexed_cat_n ON indexed (cat, n)", &[]);
    run(
        &db,
        "CREATE UNIQUE INDEX indexed_code ON indexed (code)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE pairs (a INTEGER, b TEXT, v INTEGER, PRIMARY KEY (a, b))",
        &[],
    );
    run(
        &db,
        "INSERT INTO pairs VALUES (1, 'x', 10), (1, 'y', 11), (2, 'x', 20)",
        &[],
    );

    let p = [Value::Int(3), Value::Text("c1".into())];
    for (predicate, operator) in [
        ("n = 3", "Ordered-index lookup indexed_n"),
        ("3 = n", "Ordered-index lookup indexed_n"),
        ("n = $1", "Ordered-index lookup indexed_n"),
        ("n = 3 AND cat = 'c1'", "Ordered-index lookup indexed_cat_n"),
        (
            "cat = $2 AND n = $1 AND id > 100",
            "Ordered-index lookup indexed_cat_n",
        ),
        (
            "n = 3 AND id <> 3 AND cat IS NOT NULL",
            "Ordered-index lookup indexed_n",
        ),
        ("code = 'code-17'", "Ordered-index lookup indexed_code"),
        (
            "code = 'code-17' AND n = 3",
            "Ordered-index lookup indexed_code",
        ),
        ("code = 'missing'", "Ordered-index lookup indexed_code"),
        ("n = 99", "Ordered-index lookup indexed_n"),
        ("id = 42 AND n = 0", "Primary-key lookup"),
        ("n = 3 AND n = 4", "Ordered-index lookup indexed_n"),
        // Not provably error-free or not a conjunction of comparisons: reference scan.
        ("n = 3 OR cat = 'c1'", "Scan indexed"),
        ("n = 3 AND LENGTH(cat) > 1", "Scan indexed"),
        ("n = 3 AND cat = code", "Scan indexed"),
        ("n IS NULL", "Scan indexed"),
        ("n < 3", "Ordered-index range indexed_n"),
        // Rows with a NULL `n` have no entry in the (cat, n) index: prefix alone must scan.
        ("cat = 'c1'", "Scan indexed"),
        ("id > 100", "Primary-key range indexed"),
        ("NOT (n = 3)", "Scan indexed"),
    ] {
        let indexed = format!("SELECT id, n, cat, code FROM indexed WHERE {predicate}");
        let reference = format!("SELECT id, n, cat, code FROM plain WHERE ({predicate}) OR false");
        let chosen = plan(&db, &indexed, &p);
        assert!(chosen.starts_with(operator), "{predicate}: {chosen}");
        assert!(plan(&db, &reference, &p).starts_with("Scan plain"));
        assert_eq!(
            sorted_rows(run(&db, &indexed, &p)),
            sorted_rows(run(&db, &reference, &p)),
            "{predicate}"
        );
    }
    // A conjunct that can raise must keep the scan and keep its error.
    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.is_err()
    };
    for predicate in ["n = 99 AND cat < 5", "n = 99 AND id = 'text'"] {
        assert!(
            plan(
                &db,
                &format!("SELECT id FROM indexed WHERE {predicate}"),
                &[]
            )
            .starts_with("Scan indexed"),
            "{predicate}"
        );
        assert_eq!(
            fails(&format!("SELECT id FROM indexed WHERE {predicate}")),
            fails(&format!("SELECT id FROM plain WHERE {predicate}")),
            "{predicate}"
        );
    }
    // Composite primary keys need every key column.
    assert!(
        plan(&db, "SELECT v FROM pairs WHERE b = 'y' AND a = 1", &[])
            .starts_with("Primary-key lookup pairs")
    );
    assert_eq!(
        ints(run(&db, "SELECT v FROM pairs WHERE b = 'y' AND a = 1", &[])),
        [[11]]
    );
    assert!(plan(&db, "SELECT v FROM pairs WHERE a = 1", &[]).starts_with("Scan pairs"));
    assert_eq!(
        ints(run(&db, "SELECT v FROM pairs WHERE a = 1 ORDER BY v", &[])),
        [[10], [11]]
    );

    // Row policies and field denial hold on the lookup path, and own writes are visible.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    for (principal, denied) in [("filtered", None), ("blind", Some("n"))] {
        admin
            .grant(
                principal,
                "catalog",
                "indexed",
                AccessPolicy {
                    read: true,
                    using: Some(db_core::Expr::eq(
                        db_core::Expr::column("cat"),
                        db_core::Expr::Literal(Value::Text("c1".into())),
                    )),
                    denied_fields: denied.into_iter().map(String::from).collect(),
                    ..AccessPolicy::default()
                },
            )
            .unwrap();
    }
    admin.commit("index-grants").unwrap();
    let mut filtered = db.begin(&db.session("filtered", "catalog")).unwrap();
    let visible = execute(
        &mut filtered,
        "SELECT id, cat FROM indexed WHERE n = 3",
        &[],
    )
    .unwrap();
    assert!(!visible.rows.is_empty());
    assert!(
        visible
            .rows
            .iter()
            .all(|row| row[1] == Value::Text("c1".into()))
    );
    assert_eq!(
        visible.rows.len(),
        run(&db, "SELECT id FROM plain WHERE n = 3 AND cat = 'c1'", &[])
            .rows
            .len()
    );
    filtered.rollback().unwrap();
    let mut blind = db.begin(&db.session("blind", "catalog")).unwrap();
    assert_eq!(
        execute(&mut blind, "SELECT id FROM indexed WHERE n = 3", &[]).unwrap_err(),
        Error::Denied
    );
    blind.rollback().unwrap();
    let mut writer = db.begin(&db.admin_session("catalog")).unwrap();
    execute(
        &mut writer,
        "INSERT INTO indexed VALUES (1000, 3, 'c9', 'code-1000')",
        &[],
    )
    .unwrap();
    execute(&mut writer, "DELETE FROM indexed WHERE id = 3", &[]).unwrap();
    let own = execute(
        &mut writer,
        "SELECT id FROM indexed WHERE n = 3 AND id >= 0 ORDER BY id",
        &[],
    )
    .unwrap();
    assert!(own.rows.contains(&vec![Value::Int(1000)]));
    assert!(!own.rows.contains(&vec![Value::Int(3)]));
    writer.rollback().unwrap();
}

#[test]
fn materialized_relations_share_one_statement_byte_budget() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [17; 32])
        .unwrap()
        .with_limits(db_core::Limits {
            transaction_bytes: 64 * 1024,
            ..db_core::Limits::default()
        });
    run(
        &db,
        "CREATE TABLE blobs (id INTEGER PRIMARY KEY, body TEXT)",
        &[],
    );
    // Five rows of about 5 KiB: one copy fits the 64 KiB budget, three copies do not.
    for id in 0..5 {
        run(
            &db,
            "INSERT INTO blobs VALUES ($1, $2)",
            &[Value::Int(id), Value::Text("x".repeat(5 * 1024))],
        );
    }
    let attempt = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.map(|result| result.rows)
    };
    let limit = |sql: &str| {
        assert!(
            matches!(attempt(sql), Err(Error::ResourceLimit(_))),
            "{sql}"
        );
    };
    // A CTE referenced twice is held once; the join output has its own budget.
    assert_eq!(
        attempt(
            "WITH w AS (SELECT id, body FROM blobs) \
             SELECT a.id AS id FROM w a JOIN w b ON a.id = b.id WHERE a.id = 0"
        )
        .unwrap(),
        vec![vec![Value::Int(0)]]
    );
    // Separate materializations alive together count against one budget, at every level.
    limit(
        "SELECT a.id AS id FROM (SELECT id, body FROM blobs) AS a \
         JOIN (SELECT id, body FROM blobs) AS b ON a.id = b.id \
         JOIN (SELECT id, body FROM blobs) AS c ON b.id = c.id WHERE a.id = 0",
    );
    limit(
        "WITH a AS (SELECT id, body FROM blobs), b AS (SELECT id, body FROM blobs), \
         c AS (SELECT id, body FROM blobs) SELECT id FROM a WHERE id = 0",
    );
    limit(
        "WITH a AS (SELECT id, body FROM blobs), b AS (SELECT id, body FROM blobs) \
         SELECT d.id AS id FROM (SELECT id, body FROM blobs) AS d WHERE d.id = 0",
    );
    limit(
        "WITH a AS (SELECT id, body FROM blobs), b AS (SELECT id, body FROM blobs) \
         SELECT id FROM (SELECT id FROM (SELECT id, body FROM blobs) AS inner_d) AS outer_d",
    );
    limit(
        "SELECT id FROM (SELECT id, body FROM blobs UNION ALL SELECT id, body FROM blobs \
         UNION ALL SELECT id, body FROM blobs) AS u",
    );
    // Narrow projections stay well inside the budget.
    assert_eq!(
        attempt(
            "WITH a AS (SELECT id FROM blobs), b AS (SELECT id FROM blobs), c AS (SELECT id FROM blobs) \
             SELECT COUNT(*) AS n FROM a JOIN b ON a.id = b.id JOIN c ON b.id = c.id"
        )
        .unwrap(),
        vec![vec![Value::Int(5)]]
    );
}

#[test]
fn uncorrelated_subquery_expressions_match_hand_computed_results() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE a (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE b (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(&db, "CREATE TABLE empty (id INTEGER PRIMARY KEY)", &[]);
    run(
        &db,
        "INSERT INTO a VALUES (1, 10), (2, 20), (3, 30), (4, NULL)",
        &[],
    );
    run(&db, "INSERT INTO b VALUES (1, 20), (2, 30), (3, NULL)", &[]);
    let ids = |sql: &str, params: &[Value]| ints(run(&db, sql, params));
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE n IN (SELECT n FROM b) ORDER BY id",
            &[]
        ),
        [[2], [3]]
    );
    // Three-valued logic: a NULL in the subquery makes NOT IN unknown, never true.
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE n NOT IN (SELECT n FROM b) ORDER BY id",
            &[]
        ),
        Vec::<Vec<i64>>::new()
    );
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE n NOT IN (SELECT n FROM b WHERE n IS NOT NULL) ORDER BY id",
            &[]
        ),
        [[1]]
    );
    // An empty subquery: IN is false and NOT IN is true for every row, NULL included.
    assert_eq!(
        ids("SELECT id FROM a WHERE n IN (SELECT id FROM empty)", &[]),
        Vec::<Vec<i64>>::new()
    );
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE n NOT IN (SELECT id FROM empty) ORDER BY id",
            &[]
        ),
        [[1], [2], [3], [4]]
    );
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE n = 30) AND id < 3 ORDER BY id",
            &[]
        ),
        [[1], [2]]
    );
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE NOT EXISTS (SELECT 1 FROM empty) AND id = 1",
            &[]
        ),
        [[1]]
    );
    assert_eq!(
        ids("SELECT id FROM a WHERE EXISTS (SELECT 1 FROM empty)", &[]),
        Vec::<Vec<i64>>::new()
    );
    // Scalar subqueries: one row is its value, no row is NULL, in any clause.
    assert_eq!(
        ids("SELECT id FROM a WHERE n = (SELECT MAX(n) FROM b)", &[]),
        [[3]]
    );
    assert_eq!(
        ids("SELECT id FROM a WHERE n = (SELECT id FROM empty)", &[]),
        Vec::<Vec<i64>>::new()
    );
    assert_eq!(
        run(
            &db,
            "SELECT (SELECT id FROM empty) AS missing FROM a WHERE id = 1",
            &[]
        )
        .rows,
        vec![vec![Value::Null]]
    );
    assert_eq!(
        ids(
            "SELECT id, (SELECT COUNT(*) FROM b) AS total FROM a WHERE id <= 2 ORDER BY id",
            &[]
        ),
        [[1, 3], [2, 3]]
    );
    assert_eq!(
        ids(
            "SELECT n, COUNT(*) AS c FROM a WHERE n IS NOT NULL GROUP BY n \
             HAVING n > (SELECT MIN(n) FROM b) ORDER BY n",
            &[]
        ),
        [[30, 1]]
    );
    // Parameters in both numbering styles reach the subquery; CTEs are visible to it;
    // identical subquery text is evaluated once and reused.
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE n IN (SELECT n FROM b WHERE n >= $1) AND id > $2 ORDER BY id",
            &[Value::Int(30), Value::Int(0)]
        ),
        [[3]]
    );
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE id > ? AND n IN (SELECT n FROM b)",
            &[Value::Int(2)]
        ),
        [[3]]
    );
    assert_eq!(
        ids(
            "WITH big AS (SELECT n FROM b WHERE n > 20) \
             SELECT id FROM a WHERE n IN (SELECT n FROM big) OR n = (SELECT MIN(n) FROM a) ORDER BY id",
            &[]
        ),
        [[1], [3]]
    );
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE n IN (SELECT n FROM b) AND id IN (SELECT id FROM a WHERE n IN (SELECT n FROM b)) ORDER BY id",
            &[]
        ),
        [[2], [3]]
    );
    // Writes: the subquery is evaluated before any row changes, even over the same table.
    assert_eq!(
        run(
            &db,
            "UPDATE a SET n = (SELECT MAX(n) FROM b) WHERE id IN (SELECT id FROM a WHERE n IS NULL)",
            &[]
        )
        .affected,
        1
    );
    assert_eq!(ids("SELECT n FROM a WHERE id = 4", &[]), [[30]]);
    assert_eq!(
        run(
            &db,
            "DELETE FROM a WHERE n IN (SELECT n FROM a WHERE n >= 30)",
            &[]
        )
        .affected,
        2
    );
    assert_eq!(ids("SELECT id FROM a ORDER BY id", &[]), [[1], [2]]);

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for sql in [
        // A name that is in neither the subquery's scope nor the enclosing one.
        "SELECT id FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.n = a.missing)",
        "SELECT id FROM a WHERE n = (SELECT n FROM b)",
        "SELECT id FROM a WHERE n = (SELECT id, n FROM b WHERE id = 1)",
        "SELECT id FROM a WHERE n IN (SELECT id, n FROM b)",
        "SELECT a.id FROM a JOIN b ON a.n IN (SELECT n FROM b)",
        "EXPLAIN SELECT id FROM a WHERE n IN (SELECT n FROM b)",
        "INSERT INTO a VALUES (9, (SELECT MAX(n) FROM b))",
    ] {
        fails(sql);
    }
    assert!(matches!(
        fails("SELECT a.id FROM a JOIN b ON a.n IN (SELECT n FROM b)"),
        Error::Unsupported(_)
    ));
    assert!(matches!(
        fails("EXPLAIN SELECT id FROM a WHERE n IN (SELECT n FROM b)"),
        Error::Unsupported(_)
    ));
    // IN over a subquery shares the IN-list bound.
    run(&db, "CREATE TABLE many (id INTEGER PRIMARY KEY)", &[]);
    let values: Vec<_> = (0..1025).map(|i| format!("({i})")).collect();
    run(
        &db,
        &format!("INSERT INTO many VALUES {}", values.join(", ")),
        &[],
    );
    assert!(matches!(
        fails("SELECT id FROM a WHERE id IN (SELECT id FROM many)"),
        Error::ResourceLimit(_)
    ));
    assert_eq!(
        ids(
            "SELECT id FROM a WHERE id IN (SELECT id FROM many WHERE id < 1024) ORDER BY id",
            &[]
        ),
        [[1], [2]]
    );
    db.check_integrity().unwrap();
}

#[test]
fn subquery_expressions_keep_authorization_and_volatile_provenance() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE secrets (id TEXT PRIMARY KEY, public TEXT, secret TEXT)",
        &[],
    );
    run(&db, "INSERT INTO secrets VALUES ('a', 'p', 's')", &[]);
    run(&db, "CREATE TABLE open (id TEXT PRIMARY KEY)", &[]);
    run(&db, "INSERT INTO open VALUES ('a')", &[]);
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "secrets",
            AccessPolicy {
                read: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin
        .create_table(db_core::Table::new(
            "sessions",
            vec![db_core::Column {
                name: "id".into(),
                data_type: db_core::DataType::Text,
                nullable: false,
            }],
            vec!["id".into()],
            db_core::StoragePolicy::MemoryOnly,
        ))
        .unwrap();
    admin.commit("subquery-setup").unwrap();
    // A subquery cannot probe a denied field or an ungranted table, even when its
    // result would only decide membership.
    for sql in [
        "SELECT id FROM secrets WHERE id IN (SELECT id FROM secrets WHERE secret = 's')",
        "SELECT id FROM secrets WHERE EXISTS (SELECT 1 FROM secrets WHERE secret = 's')",
        "SELECT (SELECT secret FROM secrets) AS leaked FROM secrets",
        "SELECT id FROM secrets WHERE id IN (SELECT id FROM open)",
        "SELECT id FROM secrets WHERE EXISTS (SELECT 1 FROM open)",
    ] {
        let mut reader = db.begin(&db.session("reader", "catalog")).unwrap();
        assert_eq!(
            execute(&mut reader, sql, &[]).unwrap_err(),
            Error::Denied,
            "{sql}"
        );
        reader.rollback().unwrap();
    }
    let mut reader = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut reader,
            "SELECT public FROM secrets WHERE id IN (SELECT id FROM secrets)",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Value::Text("p".into())]]
    );
    reader.rollback().unwrap();

    // Volatile data reached through a subquery labels the whole outer result, whether the
    // subquery returned rows or not.
    for populated in [false, true] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        if populated {
            tx.insert(
                "sessions",
                db_core::Row::from([("id".into(), Value::Text("a".into()))]),
            )
            .unwrap();
        }
        for sql in [
            "SELECT id FROM open WHERE id IN (SELECT id FROM sessions)",
            "SELECT id FROM open WHERE id NOT IN (SELECT id FROM sessions)",
            "SELECT id FROM open WHERE EXISTS (SELECT 1 FROM sessions)",
            "SELECT id FROM open WHERE NOT EXISTS (SELECT 1 FROM sessions)",
            "SELECT (SELECT id FROM sessions) AS s FROM open",
            "SELECT COUNT(*) AS c FROM open WHERE id = (SELECT id FROM sessions)",
        ] {
            let result = crate::execute_labeled(&mut tx, sql, &[]).unwrap();
            assert_eq!(
                result.relation.provenance,
                Provenance::Volatile,
                "{sql} populated={populated}"
            );
            for row in &result.relation.rows {
                assert_eq!(
                    row.provenance(),
                    Provenance::Volatile,
                    "{sql} populated={populated}"
                );
            }
        }
        tx.rollback().unwrap();
    }
    // A volatile subquery can neither supply nor decide a durable write.
    for sql in [
        "INSERT INTO open SELECT (SELECT id FROM sessions) AS id FROM open",
        "INSERT INTO open SELECT 'b' AS id FROM open WHERE NOT EXISTS (SELECT 1 FROM sessions)",
        "UPDATE secrets SET public = (SELECT id FROM sessions) WHERE id = 'a'",
        "UPDATE secrets SET public = 'x' WHERE NOT EXISTS (SELECT 1 FROM sessions)",
        "DELETE FROM open WHERE id NOT IN (SELECT id FROM sessions)",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let statement = crate::execute_labeled(&mut tx, sql, &[]);
        assert!(
            statement.is_err() || tx.commit("volatile-subquery-write").is_err(),
            "{sql}"
        );
    }
    assert_eq!(
        run(&db, "SELECT id, public FROM secrets", &[]).rows,
        vec![vec![Value::Text("a".into()), Value::Text("p".into())]]
    );
    assert_eq!(
        run(&db, "SELECT id FROM open", &[]).rows,
        vec![vec![Value::Text("a".into())]]
    );
}

#[test]
fn deep_operator_chains_are_rejected_before_they_exhaust_the_stack() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(&db, "INSERT INTO t VALUES (1, 1)", &[]);
    let attempt = |sql: String| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, &sql, &[]);
        tx.rollback().unwrap();
        result
    };
    // The coverage-guided fuzzer found this shape: a long left-deep infix chain overflowed
    // the binder's stack. Run on a small stack so a regression fails here, not only under
    // a sanitizer.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn_scoped(scope, || {
                for terms in [100, 250, 500, 2_000, 4_000] {
                    for operator in [" - ", " AND n = ", " || "] {
                        let chain = vec!["1"; terms].join(operator);
                        for sql in [
                            format!("SELECT {chain} AS v FROM t"),
                            format!("SELECT id FROM t WHERE n = {chain}"),
                            format!("UPDATE t SET n = {chain} WHERE id = 1"),
                            format!("DELETE FROM t WHERE n = {chain}"),
                            format!("SELECT id FROM t WHERE n IN (SELECT {chain} FROM t)"),
                        ] {
                            assert!(
                                matches!(attempt(sql), Err(Error::ResourceLimit(_))),
                                "{terms} terms of {operator:?}"
                            );
                        }
                    }
                }
                // Far beyond the binder's depth: refused from the token stream, before a
                // tree that deep is ever built.
                for sql in [
                    format!("SELECT {} AS v FROM t", vec!["1"; 200_000].join(" - ")),
                    format!(
                        "SELECT {} AS v FROM t",
                        vec!["n"; 200_000].join("::INTEGER")
                    ),
                    format!(
                        "SELECT id FROM t WHERE {}",
                        vec!["n = 1"; 100_000].join(" OR ")
                    ),
                ] {
                    assert!(matches!(attempt(sql), Err(Error::ResourceLimit(_))));
                }
            })
            .unwrap()
            .join()
            .unwrap();
    });
    // Ordinary wide statements are unaffected: separators reset the bound.
    let values: Vec<_> = (2..600).map(|i| format!("({i}, {i})")).collect();
    run(
        &db,
        &format!("INSERT INTO t VALUES {}", values.join(", ")),
        &[],
    );
    let list: Vec<_> = (0..600).map(|i| i.to_string()).collect();
    assert_eq!(
        run(
            &db,
            &format!(
                "SELECT COUNT(*) AS c FROM t WHERE id IN ({})",
                list.join(", ")
            ),
            &[]
        )
        .rows,
        vec![vec![Value::Int(599)]]
    );
    assert_eq!(
        run(
            &db,
            "SELECT 1 + 2 + 3 + 4 + 5 + 6 + 7 + 8 + 9 + 10 AS v FROM t WHERE id = 1 AND n = 1 AND id < 5",
            &[]
        )
        .rows,
        vec![vec![Value::Int(55)]]
    );
}

#[test]
fn drop_table_uses_the_migration_path_and_survives_reopen() {
    let directory = tempfile::tempdir().unwrap();
    {
        let db = Database::open(directory.path(), [17; 32]).unwrap();
        run(&db, "CREATE TABLE parents (id INTEGER PRIMARY KEY)", &[]);
        run(
            &db,
            "CREATE TABLE children (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES parents(id))",
            &[],
        );
        run(
            &db,
            "CREATE TABLE loose (id INTEGER PRIMARY KEY, n INTEGER)",
            &[],
        );
        run(&db, "CREATE INDEX loose_n ON loose (n)", &[]);
        run(&db, "INSERT INTO parents VALUES (1)", &[]);
        run(&db, "INSERT INTO children VALUES (1, 1)", &[]);
        run(&db, "INSERT INTO loose VALUES (1, 1), (2, 2)", &[]);
        run(&db, "GRANT SELECT ON loose TO reader", &[]);
        let fails = |session: db_core::Session, sql: &str| {
            let mut tx = db.begin(&session).unwrap();
            let result = execute(&mut tx, sql, &[]);
            tx.rollback().unwrap();
            result.unwrap_err()
        };
        let admin = || db.admin_session("catalog");
        // A referenced table is kept unless CASCADE is explicit; only admins may drop.
        assert!(matches!(
            fails(admin(), "DROP TABLE parents"),
            Error::Validation(_)
        ));
        assert_eq!(fails(admin(), "DROP TABLE missing"), Error::NotFound);
        assert_eq!(
            fails(db.session("reader", "catalog"), "DROP TABLE loose"),
            Error::Denied
        );
        for sql in [
            "DROP TABLE IF EXISTS loose",
            "DROP TABLE loose, parents",
            "DROP TEMPORARY TABLE loose",
        ] {
            assert!(
                matches!(fails(admin(), sql), Error::Unsupported(_)),
                "{sql}"
            );
        }
        assert_eq!(
            run(&db, "SELECT COUNT(*) AS c FROM parents", &[]).rows,
            vec![vec![Value::Int(1)]]
        );
        // A rolled-back drop changes nothing.
        let mut tx = db.begin(&admin()).unwrap();
        // Its index and grant are dependencies too: the core wants CASCADE spelled out.
        assert!(matches!(
            execute(&mut tx, "DROP TABLE loose", &[]).unwrap_err(),
            Error::Validation(_)
        ));
        tx.rollback().unwrap();
        let mut tx = db.begin(&admin()).unwrap();
        execute(&mut tx, "DROP TABLE loose CASCADE", &[]).unwrap();
        assert_eq!(
            execute(&mut tx, "SELECT id FROM loose", &[]).unwrap_err(),
            Error::NotFound
        );
        tx.rollback().unwrap();
        assert_eq!(
            run(&db, "SELECT COUNT(*) AS c FROM loose", &[]).rows,
            vec![vec![Value::Int(2)]]
        );

        run(&db, "DROP TABLE loose CASCADE", &[]);
        run(&db, "DROP TABLE children", &[]);
        run(&db, "DROP TABLE parents", &[]);
        assert_eq!(fails(admin(), "SELECT id FROM loose"), Error::NotFound);
        // The name is free again and carries no rows, index or grant from before.
        run(
            &db,
            "CREATE TABLE loose (id INTEGER PRIMARY KEY, n INTEGER)",
            &[],
        );
        assert_eq!(
            run(&db, "SELECT COUNT(*) AS c FROM loose", &[]).rows,
            vec![vec![Value::Int(0)]]
        );
        let tx = db.begin(&admin()).unwrap();
        assert!(tx.table("loose").unwrap().indexes.is_empty());
        drop(tx);
        assert_eq!(
            fails(db.session("reader", "catalog"), "SELECT id FROM loose"),
            Error::Denied
        );
        db.check_integrity().unwrap();
    }
    let db = Database::open(directory.path(), [17; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(&mut tx, "SELECT id FROM parents", &[]).unwrap_err(),
        Error::NotFound
    );
    tx.rollback().unwrap();
    assert_eq!(
        run(&db, "SELECT COUNT(*) AS c FROM loose", &[]).rows,
        vec![vec![Value::Int(0)]]
    );
    db.check_integrity().unwrap();
}

#[test]
fn grant_and_revoke_change_only_the_two_table_privileges() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT, secret TEXT)",
        &[],
    );
    run(&db, "CREATE TABLE other (id TEXT PRIMARY KEY)", &[]);
    run(&db, "INSERT INTO notes VALUES ('a', 'one', 's')", &[]);
    let attempt = |principal: &str, tenant: &str, sql: &str| {
        let mut tx = db.begin(&db.session(principal, tenant)).unwrap();
        let result = execute(&mut tx, sql, &[]);
        if result.is_ok() {
            tx.rollback().unwrap();
        }
        result.map(|result| result.rows.len())
    };
    let read = "SELECT id FROM notes";
    let write = "UPDATE notes SET body = 'x' WHERE id = 'a'";
    // Default deny, then exactly what was granted, for the named principal and tenant only.
    assert_eq!(attempt("ana", "catalog", read), Err(Error::Denied));
    run(&db, "GRANT SELECT ON notes TO ana", &[]);
    assert_eq!(attempt("ana", "catalog", read), Ok(1));
    assert_eq!(attempt("ana", "catalog", write), Err(Error::Denied));
    assert_eq!(
        attempt("ana", "catalog", "SELECT id FROM other"),
        Err(Error::Denied)
    );
    assert_eq!(attempt("bo", "catalog", read), Err(Error::Denied));
    assert_eq!(attempt("ana", "elsewhere", read), Err(Error::Denied));
    run(
        &db,
        "GRANT INSERT, UPDATE, DELETE ON TABLE notes TO ana",
        &[],
    );
    assert_eq!(attempt("ana", "catalog", write), Ok(0));
    run(&db, "REVOKE INSERT, UPDATE, DELETE ON notes FROM ana", &[]);
    assert_eq!(attempt("ana", "catalog", write), Err(Error::Denied));
    assert_eq!(attempt("ana", "catalog", read), Ok(1));
    run(&db, "GRANT ALL ON notes, other TO bo, cy", &[]);
    for principal in ["bo", "cy"] {
        assert_eq!(attempt(principal, "catalog", write), Ok(0));
        assert_eq!(attempt(principal, "catalog", "SELECT id FROM other"), Ok(0));
    }
    run(&db, "REVOKE ALL PRIVILEGES ON notes FROM bo", &[]);
    assert_eq!(attempt("bo", "catalog", read), Err(Error::Denied));
    assert_eq!(attempt("bo", "catalog", "SELECT id FROM other"), Ok(0));
    assert_eq!(attempt("cy", "catalog", read), Ok(1));

    // Row conditions and field denials set natively survive GRANT and REVOKE.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "dee",
            "catalog",
            "notes",
            AccessPolicy {
                read: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                using: Some(db_core::Expr::eq(
                    db_core::Expr::column("id"),
                    db_core::Expr::Literal(Value::Text("zzz".into())),
                )),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("native-policy").unwrap();
    run(&db, "REVOKE SELECT ON notes FROM dee", &[]);
    assert_eq!(attempt("dee", "catalog", read), Err(Error::Denied));
    run(&db, "GRANT SELECT ON notes TO dee", &[]);
    assert_eq!(attempt("dee", "catalog", read), Ok(0));
    assert_eq!(
        attempt("dee", "catalog", "SELECT secret FROM notes"),
        Err(Error::Denied)
    );

    let fails = |principal: Option<&str>, sql: &str| {
        let session = match principal {
            Some(principal) => db.session(principal, "catalog"),
            None => db.admin_session("catalog"),
        };
        let mut tx = db.begin(&session).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    // Only an admin grants; a grantee cannot pass privileges on or widen its own.
    assert_eq!(
        fails(Some("cy"), "GRANT SELECT ON notes TO bo"),
        Error::Denied
    );
    assert_eq!(
        fails(Some("ana"), "GRANT ALL ON notes TO ana"),
        Error::Denied
    );
    assert_eq!(
        fails(Some("cy"), "REVOKE SELECT ON notes FROM ana"),
        Error::Denied
    );
    assert_eq!(
        fails(None, "GRANT SELECT ON missing TO ana"),
        Error::NotFound
    );
    // The core refuses write without read unless constraint probing is explicit.
    assert!(matches!(
        fails(None, "GRANT INSERT, UPDATE, DELETE ON other TO ana"),
        Error::Validation(_)
    ));
    assert!(matches!(
        fails(None, "REVOKE SELECT ON notes FROM cy"),
        Error::Validation(_)
    ));
    for sql in [
        "GRANT INSERT ON notes TO ana",
        "GRANT UPDATE, DELETE ON notes TO ana",
        "GRANT SELECT (body) ON notes TO ana",
        "GRANT SELECT ON notes TO ana WITH GRANT OPTION",
        "GRANT SELECT ON notes TO ROLE readers",
        "GRANT SELECT ON ALL TABLES IN SCHEMA public TO ana",
        "GRANT USAGE ON notes TO ana",
        "REVOKE GRANT OPTION FOR SELECT ON notes FROM ana",
        "REVOKE SELECT ON notes FROM ana CASCADE",
    ] {
        assert!(
            matches!(
                fails(None, sql),
                Error::Unsupported(_) | Error::Validation(_)
            ),
            "{sql}"
        );
    }
    assert_eq!(attempt("ana", "catalog", read), Ok(1));
    assert_eq!(attempt("ana", "catalog", write), Err(Error::Denied));
    db.check_integrity().unwrap();
}

#[test]
fn index_range_scans_match_reference_scans() {
    let (_directory, db) = database();
    // `plain` has no secondary index, so every query on it is the reference scan.
    for table in ["ranged", "plain"] {
        run(
            &db,
            &format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, n INTEGER, cat TEXT NOT NULL, \
                 word TEXT, price DECIMAL(10, 2), ratio DOUBLE)"
            ),
            &[],
        );
        let words = ["", "a", "ab", "abc", "b", "ba", "zz"];
        for i in 0..240i64 {
            let n = if i % 13 == 0 {
                Value::Null
            } else {
                Value::Int(i % 17 - 8)
            };
            let word = if i % 19 == 0 {
                Value::Null
            } else {
                Value::Text(words[(i % 7) as usize].into())
            };
            run(
                &db,
                &format!("INSERT INTO {table} VALUES ($1, $2, $3, $4, $5, $6)"),
                &[
                    Value::Int(i),
                    n,
                    Value::Text(format!("c{}", i % 4)),
                    word,
                    Value::Decimal {
                        coefficient: i128::from(i % 23 - 11) * 25,
                        scale: 2,
                    },
                    Value::Float((i % 9 - 4) as f64 * 0.5),
                ],
            );
        }
    }
    for (name, columns) in [
        ("ranged_n", "n"),
        ("ranged_word", "word"),
        ("ranged_price", "price"),
        ("ranged_ratio", "ratio"),
        ("ranged_cat_n", "cat, n"),
    ] {
        run(
            &db,
            &format!("CREATE INDEX {name} ON ranged ({columns})"),
            &[],
        );
    }
    let p = [
        Value::Int(-3),
        Value::Int(4),
        Value::Text("ab".into()),
        Value::Decimal {
            coefficient: -50,
            scale: 2,
        },
        Value::Float(0.5),
    ];
    for (predicate, operator) in [
        ("n > 3", "Ordered-index range ranged_n"),
        ("n >= 3", "Ordered-index range ranged_n"),
        ("n < -3", "Ordered-index range ranged_n"),
        ("n <= -3", "Ordered-index range ranged_n"),
        ("n > $1 AND n <= $2", "Ordered-index range ranged_n"),
        ("$1 < n AND $2 >= n", "Ordered-index range ranged_n"),
        ("n >= 0 AND n < 0", "Ordered-index range ranged_n"),
        ("n > 5 AND n < 2", "Ordered-index range ranged_n"),
        ("n > 100", "Ordered-index range ranged_n"),
        ("n < -100", "Ordered-index range ranged_n"),
        ("n >= -8 AND n <= 8", "Ordered-index range ranged_n"),
        (
            "n > 2 AND n > 5 AND n < 7 AND id <> 0",
            "Ordered-index range ranged_n",
        ),
        (
            "n > 2 AND cat IS NOT NULL AND id >= 0",
            "Ordered-index range ranged_n",
        ),
        ("word > 'a'", "Ordered-index range ranged_word"),
        (
            "word >= 'a' AND word < 'b'",
            "Ordered-index range ranged_word",
        ),
        ("word > ''", "Ordered-index range ranged_word"),
        ("word >= ''", "Ordered-index range ranged_word"),
        ("word < 'ab'", "Ordered-index range ranged_word"),
        ("word <= $3", "Ordered-index range ranged_word"),
        (
            "word > 'abc' AND word <= 'zz'",
            "Ordered-index range ranged_word",
        ),
        ("price > $4", "Ordered-index range ranged_price"),
        (
            "price >= -0.50 AND price < 1.25",
            "Ordered-index range ranged_price",
        ),
        ("ratio > $5", "Ordered-index range ranged_ratio"),
        (
            "ratio >= $5 AND ratio <= $5",
            "Ordered-index range ranged_ratio",
        ),
        ("cat = 'c1'", "Scan ranged"),
        ("cat = 'c1' AND n > 0", "Ordered-index range ranged_cat_n"),
        (
            "cat = 'c2' AND n >= -2 AND n < 3",
            "Ordered-index range ranged_cat_n",
        ),
        ("n <= 0 AND cat = 'c3'", "Ordered-index range ranged_cat_n"),
        (
            "cat = 'missing' AND n > 0",
            "Ordered-index range ranged_cat_n",
        ),
        // Exact key lookups still win over ranges.
        ("n = 3 AND n > 0", "Ordered-index lookup ranged_n"),
        (
            "cat = 'c1' AND n = 2 AND n < 5",
            "Ordered-index lookup ranged_cat_n",
        ),
        // Mixed numeric scale or type, a fallible conjunct, OR, or a NULL bound: scan.
        ("price > 1", "Scan ranged"),
        ("price > 1.5", "Scan ranged"),
        ("n > 1.5", "Scan ranged"),
        ("n > 3 OR n < -3", "Scan ranged"),
        ("n > 3 AND LENGTH(cat) > 1", "Scan ranged"),
        ("n > NULL", "Scan ranged"),
        ("cat > 'c1'", "Scan ranged"),
        ("id > 100 AND id < 120", "Primary-key range ranged"),
    ] {
        let ranged = format!("SELECT id, n, cat, word, price, ratio FROM ranged WHERE {predicate}");
        let reference = format!(
            "SELECT id, n, cat, word, price, ratio FROM plain WHERE ({predicate}) OR false"
        );
        let chosen = plan(&db, &ranged, &p);
        assert!(chosen.starts_with(operator), "{predicate}: {chosen}");
        assert_eq!(
            sorted_rows(run(&db, &ranged, &p)),
            sorted_rows(run(&db, &reference, &p)),
            "{predicate}"
        );
    }
    // Ordering, limits and aggregates over a range agree with the reference.
    for tail in [
        "WHERE n > 0 ORDER BY n DESC, id LIMIT 7",
        "WHERE word >= 'a' AND word < 'c' ORDER BY word, id LIMIT 5 OFFSET 3",
        "WHERE cat = 'c0' AND n >= 0 ORDER BY id",
    ] {
        assert_eq!(
            run(&db, &format!("SELECT id FROM ranged {tail}"), &[]).rows,
            run(&db, &format!("SELECT id FROM plain {tail}"), &[]).rows,
            "{tail}"
        );
    }
    assert_eq!(
        run(
            &db,
            "SELECT COUNT(*) AS c, MIN(n) AS lo, MAX(n) AS hi FROM ranged WHERE n > -2 AND n < 6",
            &[]
        )
        .rows,
        run(
            &db,
            "SELECT COUNT(*) AS c, MIN(n) AS lo, MAX(n) AS hi FROM plain WHERE n > -2 AND n < 6",
            &[]
        )
        .rows
    );

    // Row policy and field denial hold on the range path; own writes are visible.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    for (principal, denied) in [("filtered", None), ("blind", Some("n"))] {
        admin
            .grant(
                principal,
                "catalog",
                "ranged",
                AccessPolicy {
                    read: true,
                    using: Some(db_core::Expr::eq(
                        db_core::Expr::column("cat"),
                        db_core::Expr::Literal(Value::Text("c1".into())),
                    )),
                    denied_fields: denied.into_iter().map(String::from).collect(),
                    ..AccessPolicy::default()
                },
            )
            .unwrap();
    }
    admin.commit("range-grants").unwrap();
    let mut filtered = db.begin(&db.session("filtered", "catalog")).unwrap();
    let visible = execute(&mut filtered, "SELECT id, cat FROM ranged WHERE n > 0", &[]).unwrap();
    assert_eq!(
        visible.rows.len(),
        run(&db, "SELECT id FROM plain WHERE n > 0 AND cat = 'c1'", &[])
            .rows
            .len()
    );
    assert!(!visible.rows.is_empty());
    assert!(
        visible
            .rows
            .iter()
            .all(|row| row[1] == Value::Text("c1".into()))
    );
    filtered.rollback().unwrap();
    let mut blind = db.begin(&db.session("blind", "catalog")).unwrap();
    assert_eq!(
        execute(&mut blind, "SELECT id FROM ranged WHERE n > 0", &[]).unwrap_err(),
        Error::Denied
    );
    blind.rollback().unwrap();
    let mut writer = db.begin(&db.admin_session("catalog")).unwrap();
    execute(
        &mut writer,
        "INSERT INTO ranged VALUES (1000, 7, 'c9', 'new', 1.00, $1)",
        &[Value::Float(0.5)],
    )
    .unwrap();
    execute(&mut writer, "UPDATE ranged SET n = -8 WHERE id = 7", &[]).unwrap();
    execute(&mut writer, "DELETE FROM ranged WHERE id = 24", &[]).unwrap();
    let own = execute(&mut writer, "SELECT id FROM ranged WHERE n >= 7", &[]).unwrap();
    assert!(own.rows.contains(&vec![Value::Int(1000)]));
    assert!(!own.rows.contains(&vec![Value::Int(7)]));
    assert!(!own.rows.contains(&vec![Value::Int(24)]));
    let low = execute(&mut writer, "SELECT id FROM ranged WHERE n <= -8", &[]).unwrap();
    assert!(low.rows.contains(&vec![Value::Int(7)]));
    writer.rollback().unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn on_delete_actions_from_sql_cascade_null_and_reject_unsupported_forms() {
    let (_directory, database) = database();
    run(
        &database,
        "CREATE TABLE owners (id INTEGER PRIMARY KEY)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE items (id INTEGER PRIMARY KEY, owner INTEGER NOT NULL REFERENCES owners(id) ON DELETE CASCADE)",
        &[],
    );
    run(
        &database,
        "CREATE TABLE loans (id INTEGER PRIMARY KEY, owner INTEGER, FOREIGN KEY (owner) REFERENCES owners(id) ON DELETE SET NULL)",
        &[],
    );
    run(
        &database,
        "CREATE EDGE TYPE knows (id INTEGER PRIMARY KEY, a INTEGER NOT NULL, b INTEGER NOT NULL) FROM owners(a) TO owners(b) ON DELETE CASCADE",
        &[],
    );
    run(&database, "INSERT INTO owners VALUES (1), (2)", &[]);
    run(&database, "INSERT INTO items VALUES (1, 1), (2, 2)", &[]);
    run(&database, "INSERT INTO loans VALUES (1, 1), (2, 2)", &[]);
    run(
        &database,
        "INSERT INTO knows VALUES (1, 1, 2), (2, 2, 2)",
        &[],
    );
    run(&database, "DELETE FROM owners WHERE id = 1", &[]);
    let session = database.admin_session("catalog");
    let mut tx = database.begin(&session).unwrap();
    assert_eq!(tx.scan("items").unwrap().rows.len(), 1);
    assert_eq!(tx.scan("knows").unwrap().rows.len(), 1);
    let loans = tx.scan("loans").unwrap().rows;
    assert_eq!(loans.len(), 2);
    assert_eq!(
        loans
            .iter()
            .filter(|r| r.values()["owner"] == Value::Null)
            .count(),
        1
    );
    for unsupported in [
        "CREATE TABLE a (id INTEGER PRIMARY KEY, o INTEGER REFERENCES owners(id) ON DELETE SET DEFAULT)",
        "CREATE TABLE b (id INTEGER PRIMARY KEY, o INTEGER REFERENCES owners(id) ON UPDATE CASCADE)",
        "CREATE TABLE c (id INTEGER PRIMARY KEY, o INTEGER NOT NULL REFERENCES owners(id) ON DELETE SET NULL)",
    ] {
        let mut tx = database.begin(&session).unwrap();
        assert!(execute(&mut tx, unsupported, &[]).is_err(), "{unsupported}");
    }
}

#[test]
fn fulltext_ddl_selects_a_stored_analyzer_and_sql_search_uses_the_query_language() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE articles (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
        &[],
    );
    run(
        &db,
        "INSERT INTO articles VALUES (1, 'Running shoes'), (2, 'He runs to the café'), (3, 'Cafes of Paris'), (4, 'walking')",
        &[],
    );
    run(
        &db,
        "CREATE FULLTEXT INDEX article_text ON articles (title) WITH (analyzer='english_v1')",
        &[],
    );
    let tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert_eq!(
        tx.table("articles").unwrap().search[0].analyzer,
        "english_v1"
    );
    drop(tx);
    let matching = |query: &str| {
        ints(run(
            &db,
            "SELECT id FROM articles WHERE SEARCH_MATCH('articles', 'article_text', id, $1) ORDER BY id",
            &[Value::Text(query.into())],
        ))
    };
    assert_eq!(matching("run"), [[1], [2]]);
    assert_eq!(matching("cafe"), [[2], [3]]);
    assert_eq!(matching("(run OR walk) NOT cafe"), [[1], [4]]);
    // Fuzzy terms are compared in analyzed form: stored "walking" is the stem "walk".
    assert_eq!(matching("walc~1"), [[4]]);
    assert_eq!(matching("walkin~1"), Vec::<Vec<i64>>::new());
    assert_eq!(matching("ca*"), [[2], [3]]);
    // Ranking by score through ordinary SQL equals the native ranking.
    let mut native = db.begin(&db.admin_session("catalog")).unwrap();
    let ranked: Vec<Vec<i64>> = native
        .search("articles", "article_text", "run^5 OR cafe", 2)
        .unwrap()
        .hits
        .iter()
        .map(|hit| match hit.key[0] {
            Value::Int(id) => vec![id],
            _ => unreachable!(),
        })
        .collect();
    native.rollback().unwrap();
    assert_eq!(ranked.len(), 2);
    assert_eq!(
        ints(run(
            &db,
            "SELECT id FROM articles WHERE SEARCH_MATCH('articles', 'article_text', id, 'run^5 OR cafe') \
             ORDER BY SEARCH_SCORE('articles', 'article_text', id, 'run^5 OR cafe') DESC, id LIMIT 2",
            &[]
        )),
        ranked
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(
            &mut tx,
            "CREATE FULLTEXT INDEX other ON articles (title) WITH (analyzer='klingon_v1')",
            &[]
        ),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn alter_table_uses_the_migration_path_for_columns_and_names() {
    let directory = tempfile::tempdir().unwrap();
    {
        let db = Database::open(directory.path(), [17; 32]).unwrap();
        run(
            &db,
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, qty INTEGER)",
            &[],
        );
        run(&db, "CREATE INDEX items_name ON items (name)", &[]);
        run(
            &db,
            "INSERT INTO items VALUES (1, 'bolt', 5), (2, 'nut', NULL), (3, 'washer', 12)",
            &[],
        );
        let fails = |session: db_core::Session, sql: &str| {
            let mut tx = db.begin(&session).unwrap();
            let result = execute(&mut tx, sql, &[]);
            tx.rollback().unwrap();
            result.unwrap_err()
        };
        let admin = || db.admin_session("catalog");
        let rows = |sql: &str| run(&db, sql, &[]).rows;

        // ADD COLUMN: nullable, or NOT NULL with a value that backfills existing rows.
        run(&db, "ALTER TABLE items ADD COLUMN note TEXT", &[]);
        run(
            &db,
            "ALTER TABLE items ADD COLUMN grade INTEGER NOT NULL DEFAULT 7",
            &[],
        );
        assert_eq!(
            rows("SELECT id, note, grade FROM items ORDER BY id"),
            [1, 2, 3].map(|id| vec![Value::Int(id), Value::Null, Value::Int(7)])
        );
        assert!(matches!(
            fails(
                admin(),
                "ALTER TABLE items ADD COLUMN must INTEGER NOT NULL"
            ),
            Error::Validation(_)
        ));
        assert!(matches!(
            fails(admin(), "ALTER TABLE items ADD COLUMN grade INTEGER"),
            Error::Validation(_)
        ));
        // The new column takes writes and constraints like any other.
        run(
            &db,
            "INSERT INTO items VALUES (4, 'pin', 1, 'spare', 2)",
            &[],
        );
        assert!(
            fails(
                admin(),
                "INSERT INTO items (id, name, grade) VALUES (5, 'x', NULL)"
            ) != Error::NotFound
        );

        // RENAME COLUMN keeps data and the index that covers it.
        run(&db, "ALTER TABLE items RENAME COLUMN name TO label", &[]);
        assert_eq!(
            rows("SELECT id FROM items WHERE label = 'nut'"),
            vec![vec![Value::Int(2)]]
        );
        assert!(
            plan(&db, "SELECT id FROM items WHERE label = 'nut'", &[])
                .starts_with("Ordered-index lookup items_name")
        );
        assert!(matches!(
            fails(admin(), "SELECT name FROM items"),
            Error::Validation(_)
        ));

        // SET NOT NULL is refused while NULLs exist, then accepted; DROP NOT NULL reverses it.
        assert!(
            fails(admin(), "ALTER TABLE items ALTER COLUMN qty SET NOT NULL") != Error::NotFound
        );
        assert_eq!(
            rows("SELECT COUNT(*) AS c FROM items WHERE qty IS NULL"),
            vec![vec![Value::Int(1)]]
        );
        run(&db, "UPDATE items SET qty = 0 WHERE qty IS NULL", &[]);
        run(&db, "ALTER TABLE items ALTER COLUMN qty SET NOT NULL", &[]);
        assert!(
            fails(
                admin(),
                "INSERT INTO items (id, label, grade) VALUES (6, 'x', 1)"
            ) != Error::NotFound
        );
        run(&db, "ALTER TABLE items ALTER COLUMN qty DROP NOT NULL", &[]);
        run(
            &db,
            "INSERT INTO items (id, label, grade) VALUES (6, 'clip', 1)",
            &[],
        );

        // A type change needs a conversion, which this SQL dialect cannot express: the core
        // refuses it and the column keeps its type and values.
        for sql in [
            "ALTER TABLE items ALTER COLUMN grade SET DATA TYPE TEXT",
            "ALTER TABLE items ALTER COLUMN qty SET DATA TYPE DECIMAL(10, 2)",
        ] {
            assert!(matches!(fails(admin(), sql), Error::Validation(_)), "{sql}");
        }
        assert_eq!(
            rows("SELECT qty FROM items WHERE id = 3"),
            vec![vec![Value::Int(12)]]
        );

        // Several actions are one migration: a failing action undoes the others.
        assert!(matches!(
            fails(
                admin(),
                "ALTER TABLE items ADD COLUMN extra INTEGER, DROP COLUMN missing"
            ),
            Error::NotFound | Error::Validation(_)
        ));
        assert!(matches!(
            fails(admin(), "SELECT extra FROM items"),
            Error::Validation(_)
        ));
        run(
            &db,
            "ALTER TABLE items ADD COLUMN extra INTEGER, DROP COLUMN note",
            &[],
        );
        assert!(matches!(
            fails(admin(), "SELECT note FROM items"),
            Error::Validation(_)
        ));
        assert_eq!(
            rows("SELECT extra FROM items WHERE id = 1"),
            vec![vec![Value::Null]]
        );
        // An indexed column is kept unless CASCADE is explicit.
        assert!(matches!(
            fails(admin(), "ALTER TABLE items DROP COLUMN label"),
            Error::Validation(_)
        ));

        // RENAME TO moves rows, indexes and grants to the new name; a rollback undoes it.
        run(&db, "GRANT SELECT ON items TO reader", &[]);
        let mut tx = db.begin(&admin()).unwrap();
        execute(&mut tx, "ALTER TABLE items RENAME TO parts", &[]).unwrap();
        tx.rollback().unwrap();
        assert_eq!(
            rows("SELECT COUNT(*) AS c FROM items"),
            vec![vec![Value::Int(5)]]
        );
        run(&db, "ALTER TABLE items RENAME TO parts", &[]);
        assert_eq!(fails(admin(), "SELECT id FROM items"), Error::NotFound);
        assert_eq!(
            rows("SELECT COUNT(*) AS c FROM parts"),
            vec![vec![Value::Int(5)]]
        );
        let mut reader = db.begin(&db.session("reader", "catalog")).unwrap();
        assert_eq!(
            execute(
                &mut reader,
                "SELECT id FROM parts WHERE label = 'bolt'",
                &[]
            )
            .unwrap()
            .rows,
            vec![vec![Value::Int(1)]]
        );
        reader.rollback().unwrap();

        // Only an admin may alter; unsupported forms are explicit.
        assert_eq!(
            fails(
                db.session("reader", "catalog"),
                "ALTER TABLE parts ADD COLUMN x INTEGER"
            ),
            Error::Denied
        );
        assert_eq!(
            fails(admin(), "ALTER TABLE missing ADD COLUMN x INTEGER"),
            Error::NotFound
        );
        for sql in [
            "ALTER TABLE IF EXISTS parts ADD COLUMN x INTEGER",
            "ALTER TABLE parts ADD COLUMN IF NOT EXISTS x INTEGER",
            "ALTER TABLE parts ADD COLUMN x INTEGER PRIMARY KEY",
            "ALTER TABLE parts ADD COLUMN x INTEGER UNIQUE",
            "ALTER TABLE parts DROP COLUMN IF EXISTS extra",
            "ALTER TABLE parts ALTER COLUMN extra SET DEFAULT 1",
            "ALTER TABLE parts ALTER COLUMN extra DROP DEFAULT",
            "ALTER TABLE parts ADD CONSTRAINT c CHECK (grade > 0)",
            "ALTER TABLE parts DROP CONSTRAINT c",
        ] {
            assert!(
                matches!(fails(admin(), sql), Error::Unsupported(_)),
                "{sql}"
            );
        }
        db.check_integrity().unwrap();
    }
    // The altered shape and data survive reopening from the log.
    let db = Database::open(directory.path(), [17; 32]).unwrap();
    assert_eq!(
        run(
            &db,
            "SELECT id, label, grade, extra FROM parts WHERE id = 4",
            &[]
        )
        .rows,
        vec![vec![
            Value::Int(4),
            Value::Text("pin".into()),
            Value::Int(2),
            Value::Null
        ]]
    );
    assert!(
        plan(&db, "SELECT id FROM parts WHERE label = 'pin'", &[])
            .starts_with("Ordered-index lookup items_name")
    );
    db.check_integrity().unwrap();
}

#[test]
fn index_probe_joins_match_scan_joins_and_skip_the_inner_scan() {
    let (_directory, db) = database();
    // `big` is probed through its primary key and indexes. `flat` holds the same rows
    // with no usable key on the joined columns, so every join against it is the scan.
    run(
        &db,
        "CREATE TABLE big (id INTEGER PRIMARY KEY, n INTEGER, code TEXT NOT NULL)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE flat (rid INTEGER PRIMARY KEY, id INTEGER, n INTEGER, code TEXT NOT NULL)",
        &[],
    );
    let rows = |extra: bool| -> String {
        (0..300)
            .map(|i| {
                let n = if i % 11 == 0 {
                    "NULL".to_string()
                } else {
                    (i % 7).to_string()
                };
                let rid = if extra {
                    format!("{i}, ")
                } else {
                    String::new()
                };
                format!("({rid}{i}, {n}, 'code-{i}')")
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    run(&db, &format!("INSERT INTO big VALUES {}", rows(false)), &[]);
    run(&db, &format!("INSERT INTO flat VALUES {}", rows(true)), &[]);
    run(&db, "CREATE INDEX big_n ON big (n)", &[]);
    run(&db, "CREATE UNIQUE INDEX big_code ON big (code)", &[]);
    run(
        &db,
        "CREATE TABLE small (sid INTEGER PRIMARY KEY, k INTEGER, t TEXT, d DECIMAL(10, 1))",
        &[],
    );
    // NULL keys, duplicates, keys with no match, and a decimal of another scale.
    run(
        &db,
        "INSERT INTO small VALUES (1, 5, 'code-5', 5.0), (2, 5, 'code-7', 6.0), (3, NULL, NULL, NULL), \
         (4, 999, 'missing', 999.0), (5, 0, 'code-0', 0.0), (6, 3, 'code-3', 3.5)",
        &[],
    );
    run(&db, "CREATE TABLE many (k INTEGER PRIMARY KEY)", &[]);
    let many: Vec<_> = (0..300).map(|i| format!("({i})")).collect();
    run(
        &db,
        &format!("INSERT INTO many VALUES {}", many.join(", ")),
        &[],
    );

    for (query, operator) in [
        (
            "SELECT s.sid, b.id, b.n FROM small s JOIN {T} b ON s.k = b.id",
            Some("Index-probe join b on id via primary key"),
        ),
        (
            "SELECT s.sid, b.id, b.n FROM small s LEFT JOIN {T} b ON b.id = s.k",
            Some("Index-probe join b on id via primary key"),
        ),
        (
            "SELECT s.sid, b.id FROM small s JOIN {T} b ON s.k = b.n",
            Some("Index-probe join b on n via big_n"),
        ),
        (
            "SELECT s.sid, b.id FROM small s LEFT JOIN {T} b ON s.k = b.n WHERE b.id IS NULL OR b.id > 100",
            Some("Index-probe join b on n via big_n"),
        ),
        (
            "SELECT s.sid, b.id FROM small s LEFT JOIN {T} b ON s.t = b.code",
            Some("Index-probe join b on code via big_code"),
        ),
        (
            "SELECT s.sid, b.id, c.id FROM small s JOIN {T} b ON s.k = b.id JOIN {T} c ON c.n = b.n",
            Some("Index-probe join c on n via big_n"),
        ),
        // Outer keys of another scale, or too many of them: eligible, falls back to the scan.
        (
            "SELECT s.sid, b.id FROM small s JOIN {T} b ON s.d = b.id",
            Some("Index-probe join b on id via primary key"),
        ),
        (
            "SELECT m.k, b.code FROM many m JOIN {T} b ON m.k = b.id",
            Some("Index-probe join b on id via primary key"),
        ),
        // A RIGHT join needs every inner row; extra conjuncts could raise on skipped pairs.
        (
            "SELECT s.sid, b.id FROM small s RIGHT JOIN {T} b ON s.k = b.id",
            None,
        ),
        (
            "SELECT s.sid, b.id FROM small s JOIN {T} b ON s.k = b.id AND b.n > 0",
            None,
        ),
        (
            "SELECT s.sid, b.id FROM small s JOIN {T} b ON s.k < b.id",
            None,
        ),
    ] {
        let probed = query.replace("{T}", "big");
        let reference = query.replace("{T}", "flat");
        let chosen = plan(&db, &probed, &[]);
        assert_eq!(
            operator.is_some_and(|operator| chosen.contains(operator)),
            operator.is_some(),
            "{query}: {chosen}"
        );
        assert_eq!(
            chosen.contains("Index-probe"),
            operator.is_some(),
            "{query}"
        );
        assert!(
            !plan(&db, &reference, &[]).contains("Index-probe"),
            "{query}"
        );
        assert_eq!(
            sorted_rows(run(&db, &probed, &[])),
            sorted_rows(run(&db, &reference, &[])),
            "{query}"
        );
    }

    // Incomparable types keep the scan and its error.
    for table in ["big", "flat"] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        assert!(matches!(
            execute(
                &mut tx,
                &format!("SELECT s.sid FROM small s JOIN {table} b ON s.t = b.id"),
                &[]
            ),
            Err(Error::Validation(_))
        ));
    }

    // The probe sees the transaction's own uncommitted writes.
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    execute(&mut tx, "INSERT INTO big VALUES (999, 5, 'code-999')", &[]).unwrap();
    execute(&mut tx, "DELETE FROM big WHERE id = 5", &[]).unwrap();
    let own = execute(
        &mut tx,
        "SELECT s.sid, b.id FROM small s JOIN big b ON s.k = b.id",
        &[],
    )
    .unwrap();
    assert_eq!(
        sorted_rows(own),
        ["[Int(4), Int(999)]", "[Int(5), Int(0)]", "[Int(6), Int(3)]"]
    );
    drop(tx);

    // With a row limit below the table size the scan join is refused; the probe join never
    // scans the inner table, so it still answers.
    let limited = db.clone().with_limits(db_core::Limits {
        rows: 100,
        ..db_core::Limits::default()
    });
    let mut tx = limited.begin(&limited.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT s.sid, b.code FROM small s JOIN big b ON s.k = b.id",
            &[]
        )
        .unwrap()
        .rows
        .len(),
        4
    );
    let mut tx = limited.begin(&limited.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(
            &mut tx,
            "SELECT s.sid, b.code FROM small s JOIN flat b ON s.k = b.id",
            &[]
        ),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn correlated_subqueries_run_per_outer_row_under_scoping_and_authorization() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT, tier INTEGER, secret INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO customers VALUES (1, 'ann', 1, 50), (2, 'bob', 2, 0), (3, 'cy', NULL, 0), (4, 'dee', 1, 0)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, cid INTEGER, amount INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO orders VALUES (10, 1, 50), (11, 1, 70), (12, 2, 5), (13, NULL, 99), (14, 4, 20)",
        &[],
    );
    run(&db, "CREATE INDEX orders_cid ON orders (cid)", &[]);
    run(&db, "CREATE TABLE nobody (id INTEGER PRIMARY KEY)", &[]);
    let ids = |sql: &str, params: &[Value]| ints(run(&db, sql, params));
    let none = Vec::<Vec<i64>>::new();

    for (sql, expected) in [
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id) ORDER BY c.id",
            vec![vec![1], vec![2], vec![4]],
        ),
        (
            "SELECT c.id FROM customers c WHERE NOT EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id)",
            vec![vec![3]],
        ),
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id AND o.amount > 10) ORDER BY c.id",
            vec![vec![1], vec![4]],
        ),
        // Scalar: a value per row, zero for an empty aggregate, NULL for no row.
        (
            "SELECT c.id, (SELECT COUNT(*) FROM orders o WHERE o.cid = c.id) AS n FROM customers c ORDER BY c.id",
            vec![vec![1, 2], vec![2, 1], vec![3, 0], vec![4, 1]],
        ),
        (
            "SELECT c.id FROM customers c WHERE (SELECT MAX(o.amount) FROM orders o WHERE o.cid = c.id) > 15 ORDER BY c.id",
            vec![vec![1], vec![4]],
        ),
        (
            "SELECT c.id FROM customers c ORDER BY (SELECT COUNT(*) FROM orders o WHERE o.cid = c.id) DESC, c.id",
            vec![vec![1], vec![2], vec![4], vec![3]],
        ),
        // IN keeps three-valued logic per row: customer 2 sees a NULL and no match.
        (
            "SELECT c.id FROM customers c WHERE c.id IN (SELECT o.cid FROM orders o WHERE o.amount > c.tier * 10) ORDER BY c.id",
            vec![vec![1], vec![4]],
        ),
        (
            "SELECT c.id FROM customers c WHERE c.id NOT IN (SELECT o.cid FROM orders o WHERE o.amount > c.tier * 10)",
            vec![vec![3]],
        ),
        // The subquery's own column wins: `id` is orders.id, not customers.id.
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders WHERE cid = c.id AND id > 12)",
            vec![vec![4]],
        ),
        // An unqualified name only the enclosing query has.
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.amount = tier * 50) ORDER BY c.id",
            vec![vec![1], vec![4]],
        ),
        // Over a join, next to an uncorrelated subquery, and under an aggregate.
        (
            "SELECT c.id, o.id FROM customers c JOIN orders o ON o.cid = c.id \
             WHERE o.amount = (SELECT MAX(x.amount) FROM orders x WHERE x.cid = c.id) ORDER BY c.id",
            vec![vec![1, 11], vec![2, 12], vec![4, 14]],
        ),
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id) \
             AND c.id < (SELECT MAX(id) FROM customers) ORDER BY c.id",
            vec![vec![1], vec![2]],
        ),
        (
            "SELECT COUNT(*) FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id)",
            vec![vec![3]],
        ),
        (
            "SELECT e.id FROM nobody e WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = e.id)",
            vec![],
        ),
        // Two levels up: the innermost query reads the outermost row, alone, ...
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE EXISTS \
             (SELECT 1 FROM orders x WHERE x.cid = c.id)) ORDER BY c.id",
            vec![vec![1], vec![2], vec![4]],
        ),
        // ... together with the row between them (orders no other of the customer beats), ...
        (
            "SELECT c.id, (SELECT COUNT(*) FROM orders o WHERE o.cid = c.id AND NOT EXISTS \
             (SELECT 1 FROM orders x WHERE x.cid = c.id AND x.amount > o.amount)) AS n \
             FROM customers c ORDER BY c.id",
            vec![vec![1, 1], vec![2, 1], vec![3, 0], vec![4, 1]],
        ),
        // ... and from a LATERAL subquery inside the correlated one.
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o, LATERAL \
             (SELECT x.id AS id FROM orders x WHERE x.cid = c.id AND x.id > o.id) t WHERE o.cid = c.id)",
            vec![vec![1]],
        ),
        // The nearest enclosing row wins a name both have: `amount` is o's, not c's.
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id AND EXISTS \
             (SELECT 1 FROM customers k WHERE k.id = c.id AND amount > 60))",
            vec![vec![1]],
        ),
    ] {
        assert_eq!(ids(sql, &[]), expected, "{sql}");
    }
    assert_eq!(
        ids(
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id AND o.amount > $1)",
            &[Value::Int(60)]
        ),
        [[1]]
    );

    let fails = |sql: &str, params: &[Value]| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, params);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for (sql, unsupported) in [
        // More than one row for some outer row.
        (
            "SELECT c.id FROM customers c WHERE 10 = (SELECT o.id FROM orders o WHERE o.cid = c.id)",
            false,
        ),
        // Unknown names fail at binding, even when there is no outer row to run for.
        (
            "SELECT e.id FROM nobody e WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = e.nope)",
            false,
        ),
        (
            "SELECT c.id FROM customers c WHERE c.id IN (SELECT o.id, o.cid FROM orders o WHERE o.cid = c.id)",
            false,
        ),
        // A nested subquery's column count, though no row makes the query around it run.
        (
            "SELECT e.id FROM nobody e WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = e.id AND o.id IN \
             (SELECT x.id, x.cid FROM orders x WHERE x.cid = e.id))",
            false,
        ),
        // A name no enclosing query has, however deep the reference sits.
        (
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE EXISTS \
             (SELECT 1 FROM orders x WHERE x.cid = c.nope))",
            false,
        ),
        (
            "SELECT c.id FROM customers c JOIN orders o ON EXISTS (SELECT 1 FROM orders x WHERE x.cid = c.id)",
            true,
        ),
    ] {
        let error = fails(sql, &[]);
        assert_eq!(
            matches!(error, Error::Unsupported(_)),
            unsupported,
            "{sql}: {error:?}"
        );
    }
    // A caller's parameter number cannot reach the outer row or subquery values that
    // execution appends after the caller's parameters.
    for sql in [
        "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id AND o.amount = $4)",
        "SELECT id FROM customers WHERE id = (SELECT MAX(id) FROM customers) AND id = $1",
    ] {
        assert!(matches!(fails(sql, &[]), Error::Validation(_)), "{sql}");
    }

    // A denied outer field is refused by name, and the outer row carries no value for it.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "customers",
            AccessPolicy {
                read: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "orders",
            AccessPolicy {
                read: true,
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("correlated-grant").unwrap();
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.amount = c.secret)",
            &[]
        )
        .unwrap_err(),
        Error::Denied
    );
    // The same from two levels down: the field's own query refuses it.
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE EXISTS \
             (SELECT 1 FROM orders x WHERE x.amount = c.secret))",
            &[]
        )
        .unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        ints(
            execute(
                &mut tx,
                "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = c.id AND o.amount > 60)",
                &[]
            )
            .unwrap()
        ),
        [[1]]
    );
    drop(tx);

    // The answer carries the label of what the subquery read.
    run(
        &db,
        "CREATE TABLE live (cid INTEGER PRIMARY KEY) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "INSERT INTO live VALUES (1)", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let labeled = execute_labeled(
        &mut tx,
        "SELECT c.id FROM customers c WHERE EXISTS (SELECT 1 FROM live l WHERE l.cid = c.id)",
        &[],
    )
    .unwrap();
    assert_eq!(labeled.relation.rows.len(), 1);
    assert_eq!(labeled.relation.provenance, Provenance::Volatile);
    assert_eq!(labeled.relation.rows[0].provenance, Provenance::Volatile);
    drop(tx);

    // Writes: every subquery is answered before the first row changes.
    assert_eq!(
        run(
            &db,
            "UPDATE customers SET tier = (SELECT COUNT(*) FROM orders o WHERE o.cid = customers.id) \
             WHERE EXISTS (SELECT 1 FROM orders o WHERE o.cid = customers.id)",
            &[]
        )
        .affected,
        3
    );
    assert_eq!(
        ids(
            "SELECT id, tier FROM customers WHERE tier IS NOT NULL ORDER BY id",
            &[]
        ),
        [[1, 2], [2, 1], [4, 1]]
    );
    // Orders 10 and 11 each see the other; a delete that saw its own writes would keep one.
    assert_eq!(
        run(
            &db,
            "DELETE FROM orders WHERE EXISTS (SELECT 1 FROM orders x WHERE x.cid = orders.cid AND x.id <> orders.id)",
            &[]
        )
        .affected,
        2
    );
    assert_eq!(
        run(
            &db,
            "DELETE FROM customers WHERE NOT EXISTS (SELECT 1 FROM orders o WHERE o.cid = customers.id)",
            &[]
        )
        .affected,
        2
    );
    assert_eq!(ids("SELECT id FROM customers ORDER BY id", &[]), [[2], [4]]);
    assert_eq!(none, ids("SELECT id FROM nobody", &[]));
    db.check_integrity().unwrap();
}

#[test]
fn window_functions_match_hand_computed_partitions_ranks_and_running_totals() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE sales (id INTEGER PRIMARY KEY, region TEXT, amount INTEGER, secret INTEGER)",
        &[],
    );
    // Ties on amount inside a region, a NULL amount, and a NULL region.
    run(
        &db,
        "INSERT INTO sales VALUES (1, 'east', 10, 1), (2, 'east', 30, 1), (3, 'east', 30, 1), \
         (4, 'east', 50, 1), (5, 'west', 20, 1), (6, 'west', NULL, 1), (7, 'west', 5, 1), \
         (8, NULL, 7, 1)",
        &[],
    );
    let rows = |sql: &str| -> Vec<Vec<Option<i64>>> {
        run(&db, sql, &[])
            .rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Int(n) => Some(n),
                        Value::Null => None,
                        other => panic!("integer or NULL, got {other:?}"),
                    })
                    .collect()
            })
            .collect()
    };
    let some = |rows: &[&[i64]]| -> Vec<Vec<Option<i64>>> {
        rows.iter()
            .map(|row| row.iter().map(|n| Some(*n)).collect())
            .collect()
    };

    // ROW_NUMBER numbers peers apart, RANK leaves gaps after them, DENSE_RANK does not.
    assert_eq!(
        rows(
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY region ORDER BY amount DESC, id) AS rn, \
             RANK() OVER (PARTITION BY region ORDER BY amount DESC) AS r, \
             DENSE_RANK() OVER (PARTITION BY region ORDER BY amount DESC) AS d \
             FROM sales WHERE region = 'east' ORDER BY id"
        ),
        some(&[&[1, 4, 4, 3], &[2, 2, 2, 2], &[3, 3, 2, 2], &[4, 1, 1, 1]])
    );
    // Running totals include every peer of the current row; COUNT(*) counts rows,
    // COUNT(amount) and SUM skip NULL. Ascending order puts the NULL amount last.
    assert_eq!(
        rows(
            "SELECT id, SUM(amount) OVER (PARTITION BY region ORDER BY amount) AS total, \
             COUNT(*) OVER (PARTITION BY region ORDER BY amount) AS n, \
             COUNT(amount) OVER (PARTITION BY region ORDER BY amount) AS present \
             FROM sales ORDER BY id"
        ),
        some(&[
            &[1, 10, 1, 1],
            &[2, 70, 3, 3],
            &[3, 70, 3, 3],
            &[4, 120, 4, 4],
            &[5, 25, 2, 2],
            &[6, 25, 3, 2],
            &[7, 5, 1, 1],
            &[8, 7, 1, 1],
        ])
    );
    // Without ORDER BY the frame is the whole partition; without PARTITION BY, every row.
    // The NULL region is a partition of its own.
    assert_eq!(
        rows(
            "SELECT id, MAX(amount) OVER (PARTITION BY region) AS top, \
             MIN(amount) OVER (PARTITION BY region) AS low, COUNT(*) OVER () AS everything, \
             SUM(amount) OVER () AS grand FROM sales ORDER BY id"
        ),
        some(&[
            &[1, 50, 10, 8, 152],
            &[2, 50, 10, 8, 152],
            &[3, 50, 10, 8, 152],
            &[4, 50, 10, 8, 152],
            &[5, 20, 5, 8, 152],
            &[6, 20, 5, 8, 152],
            &[7, 20, 5, 8, 152],
            &[8, 7, 7, 8, 152],
        ])
    );
    // A partition whose only amount is NULL sums to NULL and counts zero values.
    assert_eq!(
        rows(
            "SELECT id, SUM(amount) OVER (PARTITION BY id) AS s, COUNT(amount) OVER (PARTITION BY id) AS c \
             FROM sales WHERE id = 6"
        ),
        vec![vec![Some(6), None, Some(0)]]
    );
    // Windows see the rows WHERE kept, are usable in expressions and ORDER BY, and LIMIT
    // applies after them. Rows keep their order when the query has no ORDER BY.
    assert_eq!(
        rows(
            "SELECT id, amount * 100 / SUM(amount) OVER () AS share FROM sales \
             WHERE region = 'east' AND amount > 10 ORDER BY RANK() OVER (ORDER BY amount DESC), id LIMIT 2"
        ),
        some(&[&[4, 45], &[2, 27]])
    );
    assert_eq!(
        rows("SELECT id, ROW_NUMBER() OVER (ORDER BY amount DESC NULLS LAST) AS rn FROM sales"),
        some(&[
            &[1, 5],
            &[2, 2],
            &[3, 3],
            &[4, 1],
            &[5, 4],
            &[6, 8],
            &[7, 7],
            &[8, 6]
        ])
    );
    // The same answers as the equivalent correlated subquery, for every row.
    assert_eq!(
        rows(
            "SELECT id, COUNT(*) OVER (PARTITION BY region) AS n FROM sales WHERE region IS NOT NULL ORDER BY id"
        ),
        rows(
            "SELECT s.id, (SELECT COUNT(*) FROM sales x WHERE x.region = s.region) AS n \
             FROM sales s WHERE s.region IS NOT NULL ORDER BY s.id"
        )
    );
    // Over a join and inside a derived table that an outer query filters by rank.
    assert_eq!(
        rows(
            "SELECT t.id FROM (SELECT id, RANK() OVER (PARTITION BY region ORDER BY amount DESC) AS r \
             FROM sales WHERE region IS NOT NULL AND amount IS NOT NULL) AS t WHERE t.r = 1 ORDER BY t.id"
        ),
        some(&[&[4], &[5]])
    );
    assert_eq!(
        plan(
            &db,
            "SELECT id, RANK() OVER (ORDER BY amount) FROM sales",
            &[]
        )
        .matches("Window: ")
        .count(),
        1
    );

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for sql in [
        // Not in WHERE, GROUP BY, HAVING, JOIN ... ON, DML, or beside grouping.
        "SELECT id FROM sales WHERE ROW_NUMBER() OVER (ORDER BY id) = 1",
        "SELECT region, COUNT(*) FROM sales GROUP BY region, ROW_NUMBER() OVER (ORDER BY id)",
        "SELECT region, SUM(amount), RANK() OVER (ORDER BY id) FROM sales GROUP BY region",
        "SELECT region FROM sales GROUP BY region HAVING RANK() OVER (ORDER BY region) = 1",
        "SELECT SUM(amount), ROW_NUMBER() OVER (ORDER BY id) FROM sales",
        "SELECT a.id FROM sales a JOIN sales b ON ROW_NUMBER() OVER (ORDER BY a.id) = b.id",
        "UPDATE sales SET amount = ROW_NUMBER() OVER (ORDER BY id)",
        "DELETE FROM sales WHERE RANK() OVER (ORDER BY id) > 1",
        // Nested windows and aggregates inside a window.
        "SELECT SUM(ROW_NUMBER() OVER (ORDER BY id)) OVER () FROM sales",
        "SELECT SUM(RANK() OVER (ORDER BY id)) FROM sales",
        "SELECT SUM(SUM(amount) OVER ()) OVER () FROM sales",
        // RANGE frames, named windows, DISTINCT, FILTER, unknown functions, wrong arity.
        "SELECT SUM(amount) OVER (ORDER BY id, amount RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM sales",
        "SELECT SUM(amount) OVER (w PARTITION BY id) FROM sales WINDOW w AS (PARTITION BY region)",
        "SELECT COUNT(DISTINCT region) OVER () FROM sales",
        "SELECT SUM(amount) FILTER (WHERE id > 1) OVER () FROM sales",
        "SELECT PERCENTILE_CONT() OVER (ORDER BY id) FROM sales",
        "SELECT ROW_NUMBER(id) OVER (ORDER BY id) FROM sales",
        "SELECT RANK() OVER (ORDER BY nope) FROM sales",
    ] {
        fails(sql);
    }
    assert!(matches!(
        fails("SELECT PERCENTILE_CONT() OVER (ORDER BY id) FROM sales"),
        Error::Unsupported(_)
    ));
    // Incomparable ordering keys fail, as they do in ORDER BY.
    fails("SELECT ROW_NUMBER() OVER (ORDER BY CASE WHEN id = 1 THEN 'a' ELSE 1 END) FROM sales");

    // A denied field cannot partition, order or feed a window; other columns still can.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "sales",
            AccessPolicy {
                read: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("window-grant").unwrap();
    for sql in [
        "SELECT id, SUM(secret) OVER () FROM sales",
        "SELECT id, RANK() OVER (PARTITION BY secret ORDER BY id) FROM sales",
        "SELECT id, RANK() OVER (ORDER BY secret) FROM sales",
    ] {
        let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
        assert_eq!(
            execute(&mut tx, sql, &[]).unwrap_err(),
            Error::Denied,
            "{sql}"
        );
    }
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT COUNT(*) OVER () FROM sales WHERE id = 1",
            &[]
        )
        .unwrap()
        .rows,
        [[Value::Int(1)]]
    );
    drop(tx);

    // A window value carries the label of every row in its partition.
    run(
        &db,
        "CREATE TABLE live (id INTEGER PRIMARY KEY, n INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "INSERT INTO live VALUES (1, 4), (2, 6)", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let labeled =
        execute_labeled(&mut tx, "SELECT SUM(n) OVER () AS total FROM live", &[]).unwrap();
    assert_eq!(labeled.relation.rows.len(), 2);
    for row in &labeled.relation.rows {
        assert_eq!(row.fields["total"].value(), &Value::Int(10));
        assert_eq!(row.fields["total"].provenance(), Provenance::Volatile);
    }
}

#[test]
fn windows_over_grouped_queries_run_on_the_groups_after_having() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE sales (id INTEGER PRIMARY KEY, region TEXT, amount INTEGER, p INTEGER)",
        &[],
    );
    // Sums by region: east 120 over 4 rows, west 25 over 3, NULL region 7 over 1.
    run(
        &db,
        "INSERT INTO sales VALUES (1, 'east', 10, 1), (2, 'east', 30, 0), (3, 'east', 30, 1), \
         (4, 'east', 50, 0), (5, 'west', 20, 1), (6, 'west', NULL, 0), (7, 'west', 5, 1), (8, NULL, 7, 0)",
        &[],
    );
    let rows = |sql: &str| -> Vec<Vec<Option<i64>>> {
        run(&db, sql, &[])
            .rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Int(n) => Some(n),
                        Value::Null => None,
                        other => panic!("integer or NULL, got {other:?}"),
                    })
                    .collect()
            })
            .collect()
    };
    let some = |rows: &[&[i64]]| -> Vec<Vec<Option<i64>>> {
        rows.iter()
            .map(|row| row.iter().map(|n| Some(*n)).collect())
            .collect()
    };

    // One window row per group: ranks and totals are over the three sums.
    let grouped = rows(
        "SELECT SUM(amount) AS s, RANK() OVER (ORDER BY SUM(amount) DESC) AS r, \
         SUM(SUM(amount)) OVER () AS t, COUNT(*) AS c FROM sales GROUP BY region ORDER BY s",
    );
    assert_eq!(
        grouped,
        some(&[&[7, 3, 152, 1], &[25, 2, 152, 3], &[120, 1, 152, 4]])
    );
    // The same answer as grouping in a derived table and windowing outside it.
    assert_eq!(
        grouped,
        rows(
            "SELECT s, RANK() OVER (ORDER BY s DESC) AS r, SUM(s) OVER () AS t, c \
             FROM (SELECT SUM(amount) AS s, COUNT(*) AS c FROM sales GROUP BY region) g ORDER BY s"
        )
    );
    // HAVING removes the single-row group before the windows number and total the rest.
    assert_eq!(
        rows(
            "SELECT SUM(amount) AS s, ROW_NUMBER() OVER (ORDER BY SUM(amount)) AS rn, \
             SUM(COUNT(*)) OVER (ORDER BY SUM(amount)) AS c FROM sales GROUP BY region \
             HAVING COUNT(*) > 1 ORDER BY s"
        ),
        some(&[&[25, 1, 3], &[120, 2, 7]])
    );
    // Group keys work as partition keys; a NULL sum orders last within its partition.
    assert_eq!(
        rows(
            "SELECT p + 0 AS k, SUM(amount) AS s, \
             RANK() OVER (PARTITION BY p + 0 ORDER BY SUM(amount)) AS r, \
             LAG(SUM(amount)) OVER (PARTITION BY p + 0 ORDER BY SUM(amount)) AS prev \
             FROM sales GROUP BY region, p + 0 ORDER BY k, r"
        ),
        vec![
            vec![Some(0), Some(7), Some(1), None],
            vec![Some(0), Some(80), Some(2), Some(7)],
            vec![Some(0), None, Some(3), Some(80)],
            vec![Some(1), Some(25), Some(1), None],
            vec![Some(1), Some(40), Some(2), Some(25)],
        ]
    );
    // An aggregate without GROUP BY is one group, also when no row passes WHERE.
    assert_eq!(
        rows("SELECT SUM(amount) AS s, ROW_NUMBER() OVER () AS rn FROM sales"),
        some(&[&[152, 1]])
    );
    assert_eq!(
        rows("SELECT SUM(amount) AS s, COUNT(*) OVER () AS n FROM sales WHERE id > 100"),
        vec![vec![None, Some(1)]]
    );
    // A window orders the output of a grouped query.
    assert_eq!(
        rows(
            "SELECT COUNT(*) AS c FROM sales GROUP BY region \
             ORDER BY RANK() OVER (ORDER BY SUM(amount) DESC)"
        ),
        some(&[&[4], &[3], &[1]])
    );

    // A window in a grouped query reads only group keys and aggregates.
    for sql in [
        "SELECT region, RANK() OVER (ORDER BY amount) FROM sales GROUP BY region",
        "SELECT COUNT(*), SUM(amount) OVER (PARTITION BY region) FROM sales",
        "SELECT region, LAG(id) OVER (ORDER BY region) FROM sales GROUP BY region",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        assert!(matches!(result, Err(Error::Validation(_))), "{sql}");
    }
}

#[test]
fn lag_lead_and_rows_frames_match_hand_computed_values() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, g TEXT NOT NULL, v INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO t VALUES (1, 'a', 10), (2, 'a', 20), (3, 'a', NULL), (4, 'a', 40), (5, 'b', 5), (6, 'b', 7)",
        &[],
    );
    // One window column per query, read back in id order; None is NULL.
    let column = |window: &str| -> Vec<Option<i64>> {
        run(
            &db,
            &format!("SELECT {window} AS w FROM t ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| match row.remove(0) {
            Value::Int(n) => Some(n),
            Value::Null => None,
            other => panic!("integer or NULL, got {other:?}"),
        })
        .collect()
    };
    let by = "PARTITION BY g ORDER BY id";
    let n = |values: [i64; 6]| values.map(Some).to_vec();

    // LAG and LEAD read a row of the partition; a row holding NULL is still a row, so
    // the default applies only when there is no row.
    assert_eq!(
        column(&format!("LAG(v) OVER ({by})")),
        [None, Some(10), Some(20), None, None, Some(5)]
    );
    assert_eq!(
        column(&format!("LEAD(v, 2, -1) OVER ({by})")),
        [None, Some(40), Some(-1), Some(-1), Some(-1), Some(-1)]
    );
    assert_eq!(
        column(&format!("LEAD(v) OVER ({by})")),
        [Some(20), None, Some(40), None, Some(7), None]
    );
    assert_eq!(
        column(&format!("LAG(v, 0) OVER ({by})")),
        column("v + 0 * COUNT(*) OVER ()")
    );
    // The default is evaluated on the current row.
    assert_eq!(
        column(&format!("LAG(id, 1, id * 100) OVER ({by})")),
        n([100, 1, 2, 3, 500, 5])
    );
    // Offsets count rows of the whole result when there is no PARTITION BY.
    assert_eq!(
        column("LAG(id, 3) OVER (ORDER BY id DESC)"),
        [Some(4), Some(5), Some(6), None, None, None]
    );

    // ROWS frames count rows around the current one and stop at the partition's edges.
    assert_eq!(
        column(&format!(
            "SUM(v) OVER ({by} ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)"
        )),
        n([10, 30, 20, 40, 5, 12])
    );
    assert_eq!(
        column(&format!("MAX(v) OVER ({by} ROWS 1 PRECEDING)")),
        n([10, 20, 20, 40, 5, 7])
    );
    assert_eq!(
        column(&format!(
            "COUNT(*) OVER ({by} ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)"
        )),
        n([2, 3, 3, 2, 2, 2])
    );
    assert_eq!(
        column(&format!(
            "SUM(v) OVER ({by} ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)"
        )),
        n([70, 70, 70, 70, 12, 12])
    );
    assert_eq!(
        column(&format!(
            "SUM(v) OVER ({by} ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING)"
        )),
        n([70, 60, 40, 40, 12, 7])
    );
    // A frame that lies beyond the partition is empty: no sum, zero rows.
    assert_eq!(
        column(&format!(
            "SUM(v) OVER ({by} ROWS BETWEEN 2 FOLLOWING AND 3 FOLLOWING)"
        )),
        [Some(40), Some(40), None, None, None, None]
    );
    assert_eq!(
        column(&format!(
            "COUNT(*) OVER ({by} ROWS BETWEEN 2 FOLLOWING AND 3 FOLLOWING)"
        )),
        n([2, 1, 0, 0, 0, 0])
    );
    assert_eq!(
        column(&format!(
            "COUNT(*) OVER ({by} ROWS BETWEEN 3 PRECEDING AND 2 PRECEDING)"
        )),
        n([0, 0, 1, 2, 0, 0])
    );
    // Rows that tie on the ordering key share the default frame but not a ROWS frame.
    assert_eq!(
        column("SUM(v) OVER (ORDER BY g)"),
        n([70, 70, 70, 70, 82, 82])
    );
    assert_eq!(
        column("SUM(v) OVER (ORDER BY g ROWS UNBOUNDED PRECEDING)"),
        n([10, 30, 30, 70, 75, 82])
    );
    // With a unique ordering key the two frames are the same running total.
    assert_eq!(
        column(&format!("SUM(v) OVER ({by} ROWS UNBOUNDED PRECEDING)")),
        column(&format!("SUM(v) OVER ({by})"))
    );
    // A moving difference: the documented use of LAG beside the current value.
    assert_eq!(
        column(&format!("v - LAG(v) OVER ({by})")),
        [None, Some(10), None, None, None, Some(2)]
    );

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[Value::Int(1)]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for window in [
        "SUM(v) OVER (ORDER BY id, v RANGE BETWEEN 1 PRECEDING AND CURRENT ROW)",
        "SUM(v) OVER (PARTITION BY g GROUPS 1 PRECEDING)",
        "SUM(v) OVER (ORDER BY id GROUPS BETWEEN $1 PRECEDING AND CURRENT ROW)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED FOLLOWING AND UNBOUNDED FOLLOWING)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND UNBOUNDED PRECEDING)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 PRECEDING)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN 1 FOLLOWING AND 1 PRECEDING)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN $1 PRECEDING AND CURRENT ROW)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN 1.5 PRECEDING AND CURRENT ROW)",
        "SUM(v) OVER (ORDER BY id ROWS BETWEEN 1000001 PRECEDING AND CURRENT ROW)",
        // Ranking and navigation functions ignore frames; one is refused, not ignored.
        "ROW_NUMBER() OVER (ORDER BY id ROWS 1 PRECEDING)",
        "LAG(v) OVER (ORDER BY id ROWS 1 PRECEDING)",
        "LAG(v, $1) OVER (ORDER BY id)",
        "LAG(v, -1) OVER (ORDER BY id)",
        "LAG(v, id) OVER (ORDER BY id)",
        "LAG(v, 1, 0, 0) OVER (ORDER BY id)",
        "LAG() OVER (ORDER BY id)",
        "LAG(*) OVER (ORDER BY id)",
        "SUM(v) IGNORE NULLS OVER (ORDER BY id)",
        "LEAD(SUM(v)) OVER (ORDER BY id)",
    ] {
        fails(&format!("SELECT {window} FROM t"));
    }
    assert!(matches!(
        fails("SELECT SUM(v) OVER (ORDER BY id ROWS BETWEEN CURRENT ROW AND 1 PRECEDING) FROM t"),
        Error::Validation(_)
    ));

    // LAG carries the label of the rows it reads.
    run(
        &db,
        "CREATE TABLE live (id INTEGER PRIMARY KEY, n INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "INSERT INTO live VALUES (1, 4), (2, 6)", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let labeled = execute_labeled(
        &mut tx,
        "SELECT LAG(n, 1, 0) OVER (ORDER BY id) AS previous FROM live ORDER BY id",
        &[],
    )
    .unwrap();
    let values: Vec<_> = labeled
        .relation
        .rows
        .iter()
        .map(|row| row.fields["previous"].value().clone())
        .collect();
    assert_eq!(values, [Value::Int(0), Value::Int(4)]);
    for row in &labeled.relation.rows {
        assert_eq!(row.fields["previous"].provenance(), Provenance::Volatile);
    }
}

#[test]
fn recursive_ctes_iterate_to_a_fixpoint_within_limits_and_authorization() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE emp (id INTEGER PRIMARY KEY, boss INTEGER, secret INTEGER)",
        &[],
    );
    // Two trees: 1 -> {2 -> 4 -> 5, 3} and the lone root 6.
    run(
        &db,
        "INSERT INTO emp VALUES (1, NULL, 0), (2, 1, 0), (3, 1, 0), (4, 2, 0), (5, 4, 0), (6, NULL, 0)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE edge (id INTEGER PRIMARY KEY, a INTEGER NOT NULL, b INTEGER NOT NULL)",
        &[],
    );
    // A cycle 1 -> 2 -> 3 -> 1 and a tail 3 -> 4.
    run(
        &db,
        "INSERT INTO edge VALUES (1, 1, 2), (2, 2, 3), (3, 3, 1), (4, 3, 4)",
        &[],
    );
    let ids = |sql: &str| ints(run(&db, sql, &[]));

    // Counting: the step sees only the rows the previous round added.
    assert_eq!(
        ids(
            "WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5) SELECT n FROM r ORDER BY n"
        ),
        [[1], [2], [3], [4], [5]]
    );
    assert_eq!(
        ids(
            "WITH RECURSIVE r (n, total) AS (SELECT 1 AS a, 1 AS b UNION ALL SELECT n + 1, total + n + 1 FROM r WHERE n < 4) \
             SELECT MAX(total), COUNT(*) FROM r"
        ),
        [[10, 4]]
    );
    // A hierarchy with its depth, joined back to the table each round.
    let tree = "WITH RECURSIVE sub AS (SELECT id, 0 AS depth FROM emp WHERE id = 1 \
                UNION ALL SELECT e.id, s.depth + 1 FROM emp e JOIN sub s ON e.boss = s.id)";
    assert_eq!(
        ids(&format!("{tree} SELECT id, depth FROM sub ORDER BY id")),
        [[1, 0], [2, 1], [3, 1], [4, 2], [5, 3]]
    );
    // The result is an ordinary relation: joins, filters, aggregates and windows apply.
    assert_eq!(
        ids(&format!(
            "{tree} SELECT s.depth, COUNT(*) FROM sub s JOIN emp e ON e.id = s.id GROUP BY s.depth ORDER BY s.depth"
        )),
        [[0, 1], [1, 2], [2, 1], [3, 1]]
    );
    // Upwards: the chain of bosses of 5.
    assert_eq!(
        ids(
            "WITH RECURSIVE up (id, boss) AS (SELECT id, boss FROM emp WHERE id = 5 \
             UNION ALL SELECT e.id, e.boss FROM emp e JOIN up u ON e.id = u.boss) SELECT id FROM up ORDER BY id"
        ),
        [[1], [2], [4], [5]]
    );
    // UNION keeps each row once, so a cycle ends when a round adds nothing new.
    assert_eq!(
        ids(
            "WITH RECURSIVE reach (n) AS (SELECT 1 UNION SELECT e.b FROM edge e JOIN reach r ON e.a = r.n) \
             SELECT n FROM reach ORDER BY n"
        ),
        [[1], [2], [3], [4]]
    );
    // Under RECURSIVE, a CTE that never reads itself is evaluated once, and a later CTE
    // may read an earlier one.
    assert_eq!(
        ids(
            "WITH RECURSIVE low AS (SELECT id FROM emp WHERE id < 3 UNION ALL SELECT id FROM emp WHERE id > 5), \
             r (n) AS (SELECT id FROM low WHERE id = 6 UNION ALL SELECT n + 1 FROM r WHERE n < 8) \
             SELECT (SELECT COUNT(*) FROM low), n FROM r ORDER BY n"
        ),
        [[3, 6], [3, 7], [3, 8]]
    );
    // Column lists rename by position, with or without recursion.
    assert_eq!(
        ids("WITH r (x, y) AS (SELECT id, boss FROM emp WHERE id = 2) SELECT y, x FROM r"),
        [[1, 2]]
    );
    // An anchor that yields nothing yields nothing.
    assert_eq!(
        ids(
            "WITH RECURSIVE r (n) AS (SELECT id FROM emp WHERE id > 99 UNION ALL SELECT n + 1 FROM r) SELECT n FROM r"
        ),
        Vec::<Vec<i64>>::new()
    );
    // The recursion runs inside one statement of a write as well.
    run(&db, "CREATE TABLE nums (n INTEGER PRIMARY KEY)", &[]);
    assert_eq!(
        run(
            &db,
            "INSERT INTO nums WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 20) SELECT n FROM r",
            &[]
        )
        .affected,
        20
    );
    assert_eq!(ids("SELECT COUNT(*), MAX(n) FROM nums"), [[20, 20]]);

    let fails_with = |db: &Database, sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    // UNION ALL over a cycle never reaches a fixpoint: it stops at the row limit, as an
    // error and never as a truncated answer. So does an unbounded counter.
    let limited = db.clone().with_limits(db_core::Limits {
        rows: 200,
        ..db_core::Limits::default()
    });
    for sql in [
        "WITH RECURSIVE reach (n) AS (SELECT 1 UNION ALL SELECT e.b FROM edge e JOIN reach r ON e.a = r.n) SELECT COUNT(*) FROM reach",
        "WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT COUNT(*) FROM r",
    ] {
        assert!(
            matches!(fails_with(&limited, sql), Error::ResourceLimit(_)),
            "{sql}"
        );
    }
    // Wide rows meet the byte budget long before the row limit, and fail there.
    let narrow = db.clone().with_limits(db_core::Limits {
        transaction_bytes: 256 * 1024,
        ..db_core::Limits::default()
    });
    let wide = format!(
        "WITH RECURSIVE r (n, pad) AS (SELECT 1 AS a, '{}' AS b UNION ALL SELECT n + 1, pad FROM r WHERE n < 5000) \
         SELECT COUNT(*) FROM r",
        "x".repeat(4_096)
    );
    assert!(matches!(
        fails_with(&narrow, &wide),
        Error::ResourceLimit(_)
    ));
    assert_eq!(
        ints(run(&db, &wide.replace("n < 5000", "n < 20"), &[])),
        [[20]]
    );
    for sql in [
        // The anchor cannot read the CTE; without RECURSIVE nothing can.
        "WITH RECURSIVE r (n) AS (SELECT n FROM r UNION ALL SELECT 1) SELECT n FROM r",
        "WITH r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r",
        // Arity: column list against the anchor, and the step against the anchor.
        "WITH RECURSIVE r (n, m) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r",
        "WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1, n FROM r WHERE n < 3) SELECT n FROM r",
        "WITH r (x, x) AS (SELECT id, boss FROM emp) SELECT x FROM r",
        // Only UNION [ALL] recurses, and the body takes no ORDER BY or LIMIT.
        "WITH RECURSIVE r (n) AS (SELECT 1 INTERSECT SELECT n + 1 FROM r) SELECT n FROM r",
        "WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3 LIMIT 2) SELECT n FROM r",
        "EXPLAIN WITH RECURSIVE r (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r",
    ] {
        fails_with(&db, sql);
    }

    // A caller under a row condition recurses only through rows it may read, and a denied
    // field cannot be read at any depth.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "emp",
            AccessPolicy {
                read: true,
                using: Some(db_core::Expr::Binary {
                    left: Box::new(db_core::Expr::column("id")),
                    op: db_core::BinaryOp::Ne,
                    right: Box::new(db_core::Expr::Literal(Value::Int(4))),
                }),
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("recursive-grant").unwrap();
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        ints(
            execute(
                &mut tx,
                &format!("{tree} SELECT id FROM sub ORDER BY id"),
                &[]
            )
            .unwrap()
        ),
        [[1], [2], [3]]
    );
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "WITH RECURSIVE sub AS (SELECT id, secret FROM emp WHERE id = 1 \
             UNION ALL SELECT e.id, e.secret FROM emp e JOIN sub s ON e.boss = s.id) SELECT id FROM sub",
            &[]
        )
        .unwrap_err(),
        Error::Denied
    );
    drop(tx);

    // Rows reached through a memory-only table are labelled volatile.
    run(
        &db,
        "CREATE TABLE live (a INTEGER PRIMARY KEY, b INTEGER) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "INSERT INTO live VALUES (1, 2), (2, 3)", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let labeled = execute_labeled(
        &mut tx,
        "WITH RECURSIVE r (n) AS (SELECT id FROM emp WHERE id = 1 UNION ALL SELECT l.b FROM live l JOIN r ON l.a = r.n) \
         SELECT n FROM r ORDER BY n",
        &[],
    )
    .unwrap();
    assert_eq!(labeled.relation.rows.len(), 3);
    assert_eq!(labeled.relation.provenance, Provenance::Volatile);
}

#[test]
fn casts_convert_exactly_round_half_away_or_fail() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE c (id INTEGER PRIMARY KEY, n INTEGER, t TEXT, d DECIMAL(10, 2), f DOUBLE, b BOOLEAN)",
        &[],
    );
    run(
        &db,
        "INSERT INTO c VALUES (1, 42, '17', 12.50, CAST(2.5 AS DOUBLE), TRUE), (2, -7, '-3.456', -0.05, CAST(-2.5 AS DOUBLE), FALSE), \
         (3, NULL, NULL, NULL, NULL, NULL)",
        &[],
    );
    let one = |expression: &str, id: i64| -> Value {
        run(
            &db,
            &format!("SELECT {expression} AS v FROM c WHERE id = {id}"),
            &[],
        )
        .rows
        .remove(0)
        .remove(0)
    };
    let text = |s: &str| Value::Text(s.into());
    let decimal = |coefficient: i128, scale: u32| Value::Decimal { coefficient, scale };

    for (expression, id, expected) in [
        ("CAST(n AS TEXT)", 1, text("42")),
        ("CAST(d AS TEXT)", 2, text("-0.05")),
        ("CAST(b AS TEXT)", 1, text("true")),
        ("CAST(f AS TEXT)", 2, text("-2.5")),
        ("CAST(t AS INTEGER)", 1, Value::Int(17)),
        ("t::INTEGER + 1", 1, Value::Int(18)),
        // More fractional digits than the target keeps: half away from zero.
        ("CAST(d AS INTEGER)", 1, Value::Int(13)),
        ("CAST(d AS INTEGER)", 2, Value::Int(0)),
        ("CAST(f AS INTEGER)", 1, Value::Int(3)),
        ("CAST(f AS INTEGER)", 2, Value::Int(-3)),
        ("CAST(b AS INTEGER)", 1, Value::Int(1)),
        ("CAST(n AS BOOLEAN)", 2, Value::Bool(true)),
        ("CAST('false' AS BOOLEAN)", 1, Value::Bool(false)),
        ("CAST(n AS DOUBLE)", 1, Value::Float(42.0)),
        ("CAST(d AS DOUBLE)", 1, Value::Float(12.5)),
        ("CAST(t AS DOUBLE)", 2, Value::Float(-3.456)),
        ("CAST(n AS DECIMAL(10, 2))", 2, decimal(-700, 2)),
        ("CAST(t AS DECIMAL(10, 2))", 2, decimal(-346, 2)),
        ("CAST(d AS DECIMAL(10, 1))", 2, decimal(-1, 1)),
        ("CAST(d AS DECIMAL(10, 4))", 1, decimal(125_000, 4)),
        ("CAST(f AS DECIMAL(6, 3))", 1, decimal(2_500, 3)),
        // NULL converts to NULL of every type; a cast composes with other expressions.
        ("CAST(n AS TEXT)", 3, Value::Null),
        ("CAST(t AS DECIMAL(10, 2))", 3, Value::Null),
        ("CAST(NULL AS INTEGER)", 1, Value::Null),
        ("CAST(CAST(n AS TEXT) AS INTEGER) * 2", 1, Value::Int(84)),
        ("UPPER(CAST(b AS TEXT))", 2, text("FALSE")),
    ] {
        assert_eq!(one(expression, id), expected, "{expression} for id {id}");
    }
    // In predicates, ordering and with parameters.
    assert_eq!(
        ints(run(
            &db,
            "SELECT id FROM c WHERE CAST(t AS DECIMAL(10, 1)) < CAST($1 AS DECIMAL(10, 1)) ORDER BY CAST(d AS INTEGER) DESC",
            &[Value::Text("20".into())]
        )),
        [[1], [2]]
    );
    // Stored through a cast, the value has the column's exact type.
    run(
        &db,
        "UPDATE c SET d = CAST(t AS DECIMAL(10, 2)), n = CAST(f AS INTEGER) WHERE id = 2",
        &[],
    );
    assert_eq!(one("d", 2), decimal(-346, 2));
    assert_eq!(one("n", 2), Value::Int(-3));

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for expression in [
        // Text that is not exactly a numeral or boolean.
        "CAST('12abc' AS INTEGER)",
        "CAST(' 12' AS INTEGER)",
        "CAST('1.0' AS INTEGER)",
        "CAST('1e3' AS DOUBLE)",
        "CAST('yes' AS BOOLEAN)",
        "CAST('' AS DECIMAL(10, 2))",
        // Out of range for the target, including decimal precision.
        "CAST('9223372036854775808' AS INTEGER)",
        "CAST(1e19 AS INTEGER)",
        "CAST(12345 AS DECIMAL(5, 2))",
        // Pairs with no defined conversion.
        "CAST(f AS BOOLEAN)",
        "CAST(b AS DECIMAL(10, 2))",
    ] {
        assert!(
            matches!(
                fails(&format!("SELECT {expression} FROM c WHERE id = 1")),
                Error::Validation(_)
            ),
            "{expression}"
        );
    }
    for expression in [
        "CAST(t AS TIMESTAMP)",
        "CAST(n AS UUID)",
        "CAST(t AS UUID)",
        "CAST('2026-02-30' AS TIMESTAMP)",
        "TIMESTAMP '2026-11-23T25:00:00Z'",
        "EXTRACT(CENTURY FROM CAST(n AS TIMESTAMP))",
        "EXTRACT(YEAR FROM n)",
        "DATE_TRUNC('decade', CAST(n AS TIMESTAMP))",
        "CAST(t AS BYTEA)",
        "CAST(n AS CHAR(5))",
        "CAST(n AS VARCHAR(1))",
        "CAST(n AS BYTEA)",
        "TRY_CAST(t AS JSON)",
        "TRY_CAST(nope AS INTEGER)",
        "CAST(t AS INTEGER FORMAT '999')",
    ] {
        fails(&format!("SELECT {expression} FROM c WHERE id = 1"));
    }
    // TRY_CAST is CAST where the value converts and NULL where it does not; DECIMAL
    // without precision keeps the digits written.
    let dec = |coefficient: i128, scale| Value::Decimal { coefficient, scale };
    for (expression, expected) in [
        ("TRY_CAST('17' AS INTEGER)", Value::Int(17)),
        ("TRY_CAST('-3.456' AS INTEGER)", Value::Null),
        ("TRY_CAST('x' AS UUID)", Value::Null),
        ("TRY_CAST(-0.05 AS DECIMAL(3, 2))", dec(-5, 2)),
        ("TRY_CAST(12.50 AS DECIMAL(3, 2))", Value::Null),
        ("SAFE_CAST(TRUE AS INTEGER)", Value::Int(1)),
        ("TRY_CAST(CAST(NULL AS TEXT) AS INTEGER)", Value::Null),
        ("CAST('-3.456' AS DECIMAL)", dec(-3456, 3)),
        ("CAST('17' AS NUMERIC)", dec(17, 0)),
        ("CAST(12.50 AS DECIMAL)", dec(1250, 2)),
        ("'0.10'::DECIMAL", dec(10, 2)),
        ("TRY_CAST(TRUE AS NUMERIC)", Value::Null),
        ("TRY_CAST('1e3' AS DECIMAL)", Value::Null),
    ] {
        assert_eq!(one(expression, 1), expected, "{expression}");
    }
    // Where CAST succeeds the two agree, on stored values too.
    for column in ["n", "d", "f", "b"] {
        for id in [1, 2, 3] {
            assert_eq!(
                one(&format!("TRY_CAST({column} AS TEXT)"), id),
                one(&format!("CAST({column} AS TEXT)"), id)
            );
        }
    }
    assert!(matches!(
        fails("SELECT CAST(b AS DECIMAL) FROM c WHERE id = 1"),
        Error::Validation(_)
    ));
    // An error in the operand is not a failed conversion.
    assert!(matches!(
        fails("SELECT TRY_CAST(n / 0 AS TEXT) FROM c WHERE id = 1"),
        Error::Validation(_)
    ));

    // A UUID converts through its canonical text and a timestamp through its integer.
    let uuid = "00112233-4455-6677-8899-aabbccddeeff";
    let bytes: [u8; 16] = std::array::from_fn(|index| (index as u8) * 17);
    assert_eq!(
        run(
            &db,
            "SELECT CAST($1 AS UUID) AS v",
            &[Value::Text(uuid.to_uppercase())]
        )
        .rows,
        [[Value::Uuid(bytes)]]
    );
    assert_eq!(
        run(
            &db,
            "SELECT CAST($1 AS TEXT) AS v, $1::UUID AS w",
            &[Value::Uuid(bytes)]
        )
        .rows,
        [[Value::Text(uuid.into()), Value::Uuid(bytes)]]
    );
    // Earlier statements rewrote some rows, so compare with the stored integer.
    for id in [1, 2] {
        let Value::Int(raw) = one("n", id) else {
            panic!("row {id} holds an integer");
        };
        assert_eq!(one("CAST(n AS TIMESTAMP)", id), Value::Timestamp(raw));
        assert_eq!(
            one("CAST(CAST(n AS TIMESTAMP) AS INTEGER)", id),
            Value::Int(raw)
        );
    }
    assert_eq!(one("CAST(-7 AS TIMESTAMP)", 1), Value::Timestamp(-7));
    assert_eq!(one("CAST(n AS TIMESTAMP)", 3), Value::Null);
    // A timestamp is microseconds since 1970 in UTC, written and read as RFC 3339.
    let at = Value::Timestamp(1_795_428_930_250_000);
    for (expression, expected) in [
        ("CAST('2026-11-23T10:15:30.25Z' AS TIMESTAMP)", at.clone()),
        ("TIMESTAMP '2026-11-23 12:15:30.250+02:00'", at.clone()),
        ("CAST(1795428930250000 AS TIMESTAMP)", at.clone()),
        (
            "CAST(TIMESTAMP '2026-11-23T10:15:30.25Z' AS TEXT)",
            Value::Text("2026-11-23T10:15:30.250000Z".into()),
        ),
        (
            "CAST(CAST(0 AS TIMESTAMP) AS TEXT)",
            Value::Text("1970-01-01T00:00:00Z".into()),
        ),
        (
            "CAST(TIMESTAMP '2026-11-23' AS INTEGER)",
            Value::Int(1_795_392_000_000_000),
        ),
        (
            "EXTRACT(YEAR FROM TIMESTAMP '2026-11-23T10:15:30Z')",
            Value::Int(2026),
        ),
        (
            "EXTRACT(DOW FROM TIMESTAMP '2026-11-23T10:15:30Z')",
            Value::Int(1),
        ),
        (
            "EXTRACT(EPOCH FROM TIMESTAMP '2026-11-23T10:15:30.9Z')",
            Value::Int(1_795_428_930),
        ),
        (
            "CAST(DATE_TRUNC('month', TIMESTAMP '2026-11-23T10:15:30Z') AS TEXT)",
            Value::Text("2026-11-01T00:00:00Z".into()),
        ),
        (
            "DATE_TRUNC('hour', TIMESTAMP '2026-11-23T10:15:30Z') = TIMESTAMP '2026-11-23T10:00:00Z'",
            Value::Bool(true),
        ),
        ("TRY_CAST('yesterday' AS TIMESTAMP)", Value::Null),
        ("EXTRACT(YEAR FROM CAST(NULL AS TIMESTAMP))", Value::Null),
    ] {
        assert_eq!(one(expression, 1), expected, "{expression}");
    }

    // Cast values have exactly the column types, so they store, compare and find by key.
    run(
        &db,
        "CREATE TABLE stamped (id UUID PRIMARY KEY, at TIMESTAMP)",
        &[],
    );
    run(
        &db,
        "INSERT INTO stamped VALUES (CAST('00112233-4455-6677-8899-aabbccddeeff' AS UUID), CAST(1700 AS TIMESTAMP)), \
         ('ffffffff-ffff-ffff-ffff-ffffffffffff'::UUID, 5::TIMESTAMP)",
        &[],
    );
    assert_eq!(
        run(
            &db,
            "SELECT CAST(id AS TEXT) AS id, CAST(at AS INTEGER) AS at FROM stamped \
             WHERE id = CAST($1 AS UUID) AND at > CAST(1000 AS TIMESTAMP)",
            &[Value::Text(uuid.into())]
        )
        .rows,
        [[Value::Text(uuid.into()), Value::Int(1700)]]
    );
    assert_eq!(
        run(
            &db,
            "SELECT CAST(at AS INTEGER) AS at FROM stamped ORDER BY at",
            &[]
        )
        .rows,
        [[Value::Int(5)], [Value::Int(1700)]]
    );
    // Timestamp text stores and filters like the value it names.
    run(
        &db,
        "UPDATE stamped SET at = TIMESTAMP '2026-11-23T10:15:30Z' WHERE at = CAST(5 AS TIMESTAMP)",
        &[],
    );
    assert_eq!(
        run(
            &db,
            "SELECT CAST(at AS TEXT) AS at, EXTRACT(MONTH FROM at) AS m FROM stamped \
             WHERE at >= TIMESTAMP '2026-01-01' AND DATE_TRUNC('year', at) = TIMESTAMP '2026-01-01'",
            &[]
        )
        .rows,
        [[Value::Text("2026-11-23T10:15:30Z".into()), Value::Int(11)]]
    );
    assert!(matches!(
        fails("SELECT CAST('00112233-4455-6677-8899-aabbccddeef' AS UUID) FROM c WHERE id = 1"),
        Error::Validation(_)
    ));

    // A failing cast fails the statement for the row it meets; nothing is skipped.
    assert!(matches!(
        fails("SELECT CAST(t AS INTEGER) FROM c ORDER BY id"),
        Error::Validation(_)
    ));

    // A cast keeps the label of its operand.
    run(
        &db,
        "CREATE TABLE live (id INTEGER PRIMARY KEY, t TEXT) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "INSERT INTO live VALUES (1, '5')", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let labeled =
        execute_labeled(&mut tx, "SELECT CAST(t AS INTEGER) AS v FROM live", &[]).unwrap();
    assert_eq!(labeled.relation.rows[0].fields["v"].value(), &Value::Int(5));
    assert_eq!(
        labeled.relation.rows[0].fields["v"].provenance(),
        Provenance::Volatile
    );
}

#[test]
fn full_joins_keep_both_sides_and_using_merges_the_join_column() {
    let (_directory, db) = database();
    for sql in [
        "CREATE TABLE a (id INTEGER PRIMARY KEY, k INTEGER, x INTEGER)",
        "CREATE TABLE b (id INTEGER PRIMARY KEY, k INTEGER, y INTEGER)",
        "CREATE TABLE c (id INTEGER PRIMARY KEY, k INTEGER, z INTEGER)",
        // Key 2 matches twice, 1 and 5 only on the left, 3 only on the right; NULL keys on
        // both sides never match.
        "INSERT INTO a VALUES (1, 1, 10), (2, 2, 20), (3, NULL, 30), (4, 5, 40)",
        "INSERT INTO b VALUES (1, 2, 200), (2, 2, 201), (3, 3, 300), (4, NULL, 400)",
        "INSERT INTO c VALUES (1, 3, 7), (2, 9, 8)",
    ] {
        run(&db, sql, &[]);
    }
    let rows = |sql: &str| -> Vec<Vec<Option<i64>>> {
        run(&db, sql, &[])
            .rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Int(n) => Some(n),
                        Value::Null => None,
                        other => panic!("integer or NULL, got {other:?}"),
                    })
                    .collect()
            })
            .collect()
    };
    let n = None::<i64>;

    // FULL keeps unmatched rows of both sides, padded with NULL.
    let full = rows("SELECT a.id, b.id FROM a FULL JOIN b ON a.k = b.k ORDER BY a.id, b.id");
    assert_eq!(
        full,
        vec![
            vec![Some(1), n],
            vec![Some(2), Some(1)],
            vec![Some(2), Some(2)],
            vec![Some(3), n],
            vec![Some(4), n],
            vec![n, Some(3)],
            vec![n, Some(4)],
        ]
    );
    // It is the LEFT join plus the RIGHT join's unmatched rows.
    let mut parts = rows("SELECT a.id, b.id FROM a LEFT JOIN b ON a.k = b.k");
    parts.extend(rows(
        "SELECT a.id, b.id FROM a RIGHT JOIN b ON a.k = b.k WHERE a.id IS NULL",
    ));
    let mut sorted = full.clone();
    sorted.sort();
    parts.sort();
    assert_eq!(sorted, parts);
    // A condition that is not an equality takes the nested loop and keeps both sides too.
    assert_eq!(
        rows("SELECT a.id, b.id FROM a FULL OUTER JOIN b ON a.k > b.k + 2 ORDER BY a.id, b.id"),
        vec![
            vec![Some(1), n],
            vec![Some(2), n],
            vec![Some(3), n],
            vec![Some(4), Some(1)],
            vec![Some(4), Some(2)],
            vec![n, Some(3)],
            vec![n, Some(4)],
        ]
    );

    // USING is the equality on the named columns.
    assert_eq!(
        rows("SELECT k, a.id, b.id FROM a JOIN b USING (k) ORDER BY b.id"),
        rows("SELECT a.k, a.id, b.id FROM a JOIN b ON a.k = b.k ORDER BY b.id")
    );
    assert_eq!(
        rows("SELECT k, id, x, y FROM a JOIN b USING (k, id)"),
        vec![vec![Some(2), Some(2), Some(20), Some(201)]]
    );
    // The merged column takes whichever side has the row; the qualified columns do not.
    assert_eq!(
        rows("SELECT k, a.k, b.k, x, y FROM a FULL JOIN b USING (k) ORDER BY k, a.id, b.id"),
        vec![
            vec![Some(1), Some(1), n, Some(10), n],
            vec![Some(2), Some(2), Some(2), Some(20), Some(200)],
            vec![Some(2), Some(2), Some(2), Some(20), Some(201)],
            vec![Some(3), n, Some(3), n, Some(300)],
            vec![Some(5), Some(5), n, Some(40), n],
            vec![n, n, n, Some(30), n],
            vec![n, n, n, n, Some(400)],
        ]
    );
    assert_eq!(
        rows("SELECT k, x, y FROM a RIGHT JOIN b USING (k) ORDER BY b.id"),
        vec![
            vec![Some(2), Some(20), Some(200)],
            vec![Some(2), Some(20), Some(201)],
            vec![Some(3), n, Some(300)],
            vec![n, n, Some(400)],
        ]
    );
    assert_eq!(
        rows("SELECT a.id FROM a LEFT JOIN b USING (k) WHERE k = 5 OR k = 1 ORDER BY a.id"),
        vec![vec![Some(1)], vec![Some(4)]]
    );
    // A second USING joins on the merged column: key 3 exists only in b and c.
    assert_eq!(
        rows(
            "SELECT k, x, y, z FROM a FULL JOIN b USING (k) FULL JOIN c USING (k) \
             ORDER BY k, x, y"
        ),
        vec![
            vec![Some(1), Some(10), n, n],
            vec![Some(2), Some(20), Some(200), n],
            vec![Some(2), Some(20), Some(201), n],
            vec![Some(3), n, Some(300), Some(7)],
            vec![Some(5), Some(40), n, n],
            vec![Some(9), n, n, Some(8)],
            vec![n, Some(30), n, n],
            vec![n, n, Some(400), n],
        ]
    );
    // `*` lists the merged column once, first, and not the two columns it merges.
    assert_eq!(
        run(&db, "SELECT * FROM a JOIN b USING (k) ORDER BY b.id", &[]).columns,
        ["k", "a.id", "a.x", "b.id", "b.y"]
    );
    assert_eq!(
        run(&db, "SELECT b.* FROM a JOIN b USING (k) ORDER BY b.id", &[]).columns,
        ["b.id", "b.k", "b.y"]
    );

    // A derived table or CTE can be the kept side of a RIGHT or FULL join.
    assert_eq!(
        rows(
            "SELECT a.id, d.id FROM a FULL JOIN (SELECT id, k FROM b) d ON a.k = d.k \
             ORDER BY a.id, d.id"
        ),
        full
    );
    assert_eq!(
        rows(
            "WITH d AS (SELECT id, k FROM b) SELECT a.id, d.id FROM a FULL JOIN d \
             ON a.k = d.k ORDER BY a.id, d.id"
        ),
        full
    );
    assert_eq!(
        rows(
            "SELECT k, a.id, d.id FROM a RIGHT JOIN (SELECT id, k FROM b WHERE k IS NOT NULL) d \
             USING (k) ORDER BY d.id"
        ),
        vec![
            vec![Some(2), Some(2), Some(1)],
            vec![Some(2), Some(2), Some(2)],
            vec![Some(3), n, Some(3)],
        ]
    );

    // `%` is the remainder of truncated division, binds like `*`, and is NULL on NULL.
    assert_eq!(
        rows("SELECT id % 3 AS p, -id % 3 AS q, MOD(id, 2) AS r, k % 2 AS s FROM a ORDER BY id"),
        vec![
            vec![Some(1), Some(-1), Some(1), Some(1)],
            vec![Some(2), Some(-2), Some(0), Some(0)],
            vec![Some(0), Some(0), Some(1), n],
            vec![Some(1), Some(-1), Some(0), Some(1)],
        ]
    );
    assert_eq!(
        rows("SELECT 7 + id % 2 * 3 AS v FROM a WHERE k % 2 = 1 ORDER BY id"),
        vec![vec![Some(10)], vec![Some(7)]]
    );
    assert_eq!(
        run(&db, "SELECT 7.5 % 2 AS v", &[]).rows,
        [[Value::Decimal {
            coefficient: 15,
            scale: 1
        }]]
    );

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for sql in [
        "SELECT id % 0 FROM a",
        "SELECT CAST(id AS DOUBLE) % 2 FROM a",
        "SELECT x % '2' FROM a",
        "SELECT 1 FROM a JOIN b USING (nope)",
        "SELECT 1 FROM a JOIN b USING (x)",
        "SELECT 1 FROM a JOIN b USING (k, k)",
        "SELECT 1 FROM a JOIN b USING (a.k)",
        // `id` is in both a and b, so it names no single left column.
        "SELECT 1 FROM a JOIN b USING (k) JOIN c USING (id)",
        "SELECT id FROM a JOIN b USING (k)",
    ] {
        assert!(matches!(fails(sql), Error::Validation(_)), "{sql}");
    }
    // NATURAL joins on every shared column name: here id and k.
    assert_eq!(
        rows("SELECT id, k, x, y FROM a NATURAL JOIN b"),
        rows("SELECT id, k, x, y FROM a JOIN b USING (id, k)")
    );
    assert_eq!(
        rows("SELECT id, k, x, y FROM a NATURAL LEFT JOIN b ORDER BY id"),
        rows("SELECT id, k, x, y FROM a LEFT JOIN b USING (id, k) ORDER BY id")
    );
    assert_eq!(
        rows("SELECT k, d.y FROM a NATURAL FULL JOIN (SELECT k, y FROM b) d ORDER BY k, d.y"),
        rows("SELECT k, d.y FROM a FULL JOIN (SELECT k, y FROM b) d USING (k) ORDER BY k, d.y")
    );
    assert_eq!(
        run(&db, "SELECT * FROM a NATURAL JOIN b", &[]).columns,
        ["k", "id", "a.x", "b.y"]
    );
    // No shared name: every pair, like a cross join.
    assert_eq!(
        rows("SELECT COUNT(*) AS c FROM (SELECT x FROM a) p NATURAL JOIN (SELECT y FROM b) q"),
        vec![vec![Some(16)]]
    );
    // A name the left side has twice is ambiguous.
    assert!(matches!(
        {
            let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
            let result = execute(
                &mut tx,
                "SELECT 1 FROM a JOIN b ON a.k = b.k NATURAL JOIN c",
                &[],
            );
            tx.rollback().unwrap();
            result
        },
        Err(Error::Validation(_))
    ));

    for sql in [
        "SELECT 1 FROM a FULL JOIN b",
        "SELECT 1 FROM a FULL JOIN UNNEST(JSON_EXPAND(JSON '[1]', '$')) AS item(value) ON a.k = 1",
        "SELECT 1 FROM a RIGHT JOIN UNNEST(JSON_EXPAND(JSON '[1]', '$')) AS item(value) ON a.k = 1",
    ] {
        assert!(matches!(fails(sql), Error::Unsupported(_)), "{sql}");
    }

    // USING reads the join column on both sides, so a denied one refuses the join.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    for (table, denied) in [("a", None), ("b", Some("k"))] {
        admin
            .grant(
                "reader",
                "catalog",
                table,
                AccessPolicy {
                    read: true,
                    denied_fields: denied.into_iter().map(String::from).collect(),
                    ..AccessPolicy::default()
                },
            )
            .unwrap();
    }
    admin.commit("using-grant").unwrap();
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(&mut tx, "SELECT a.id FROM a JOIN b USING (k)", &[]).unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT a.id, b.y FROM a FULL JOIN b USING (id) ORDER BY a.id",
            &[]
        )
        .unwrap()
        .rows
        .len(),
        4
    );
}

#[test]
fn value_and_ntile_window_functions_match_hand_computed_frames_and_buckets() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, g INTEGER, v INTEGER)",
        &[],
    );
    // Group 1 has a tie on v and a NULL v; group 2 has two rows.
    run(
        &db,
        "INSERT INTO t VALUES (1, 1, 10), (2, 1, 20), (3, 1, 20), (4, 1, NULL), (5, 1, 50), \
         (6, 2, 7), (7, 2, 8)",
        &[],
    );
    let rows = |sql: &str| -> Vec<Vec<Option<i64>>> {
        run(&db, sql, &[])
            .rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Int(n) => Some(n),
                        Value::Null => None,
                        other => panic!("integer or NULL, got {other:?}"),
                    })
                    .collect()
            })
            .collect()
    };
    // One column of values in id order.
    let column = |expression: &str| -> Vec<Option<i64>> {
        rows(&format!("SELECT {expression} AS c FROM t ORDER BY id"))
            .into_iter()
            .map(|row| row[0])
            .collect()
    };
    let n = None::<i64>;

    // Default frame: partition start through the current row (ids are unique).
    let by_id = "OVER (PARTITION BY g ORDER BY id)";
    assert_eq!(
        column(&format!("FIRST_VALUE(v) {by_id}")),
        [
            Some(10),
            Some(10),
            Some(10),
            Some(10),
            Some(10),
            Some(7),
            Some(7)
        ]
    );
    assert_eq!(
        column(&format!("LAST_VALUE(v) {by_id}")),
        [Some(10), Some(20), Some(20), n, Some(50), Some(7), Some(8)]
    );
    assert_eq!(
        column(&format!("NTH_VALUE(v, 2) {by_id}")),
        [n, Some(20), Some(20), Some(20), Some(20), n, Some(8)]
    );
    // The default frame ends at the last peer: ids 2 and 3 tie on v, NULL orders last.
    assert_eq!(
        column("LAST_VALUE(id) OVER (PARTITION BY g ORDER BY v)"),
        [
            Some(1),
            Some(3),
            Some(3),
            Some(4),
            Some(5),
            Some(6),
            Some(7)
        ]
    );
    // ROWS frames: the whole partition, a frame ahead of the row that runs off the
    // partition, and a three-row frame cut short at both ends.
    assert_eq!(
        column(
            "LAST_VALUE(v) OVER (PARTITION BY g ORDER BY id \
             ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)"
        ),
        [
            Some(50),
            Some(50),
            Some(50),
            Some(50),
            Some(50),
            Some(8),
            Some(8)
        ]
    );
    assert_eq!(
        column(
            "FIRST_VALUE(v) OVER (PARTITION BY g ORDER BY id \
             ROWS BETWEEN 1 FOLLOWING AND 2 FOLLOWING)"
        ),
        [Some(20), Some(20), n, Some(50), n, Some(8), n]
    );
    assert_eq!(
        column(
            "NTH_VALUE(v, 3) OVER (PARTITION BY g ORDER BY id \
             ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)"
        ),
        [n, Some(20), n, Some(50), n, n, n]
    );
    // FIRST_VALUE and LAST_VALUE are NTH_VALUE at the ends of a fixed frame.
    let whole = "OVER (PARTITION BY g ORDER BY id \
                 ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)";
    assert_eq!(
        column(&format!("FIRST_VALUE(v) {whole}")),
        column(&format!("NTH_VALUE(v, 1) {whole}"))
    );
    assert_eq!(
        column(&format!("LAST_VALUE(id) {whole}")),
        column("MAX(id) OVER (PARTITION BY g)")
    );

    // NTILE: bucket sizes differ by at most one, larger buckets first.
    assert_eq!(
        column("NTILE(2) OVER (PARTITION BY g ORDER BY id)"),
        [
            Some(1),
            Some(1),
            Some(1),
            Some(2),
            Some(2),
            Some(1),
            Some(2)
        ]
    );
    assert_eq!(
        column("NTILE(3) OVER (ORDER BY id)"),
        [
            Some(1),
            Some(1),
            Some(1),
            Some(2),
            Some(2),
            Some(3),
            Some(3)
        ]
    );
    // More buckets than rows: one row each. One bucket: everything in it.
    assert_eq!(
        column("NTILE(10) OVER (PARTITION BY g ORDER BY id)"),
        [
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(5),
            Some(1),
            Some(2)
        ]
    );
    assert_eq!(
        column("NTILE(7) OVER (ORDER BY id DESC)"),
        column("ROW_NUMBER() OVER (ORDER BY id DESC)")
    );
    assert_eq!(column("NTILE(1) OVER (ORDER BY id)"), [Some(1); 7]);

    // Over groups: the group with the larger key comes first.
    assert_eq!(
        rows(
            "SELECT g, FIRST_VALUE(SUM(v)) OVER (ORDER BY g DESC) AS f, \
             NTILE(2) OVER (ORDER BY g) AS b FROM t GROUP BY g ORDER BY g"
        ),
        vec![
            vec![Some(1), Some(15), Some(1)],
            vec![Some(2), Some(15), Some(2)]
        ]
    );

    for sql in [
        "SELECT NTILE(0) OVER (ORDER BY id) FROM t",
        "SELECT NTH_VALUE(v, 0) OVER (ORDER BY id) FROM t",
        "SELECT NTILE(id) OVER (ORDER BY id) FROM t",
        "SELECT NTILE($1) OVER (ORDER BY id) FROM t",
        "SELECT NTILE() OVER (ORDER BY id) FROM t",
        "SELECT NTILE(2, 3) OVER (ORDER BY id) FROM t",
        "SELECT FIRST_VALUE() OVER (ORDER BY id) FROM t",
        "SELECT LAST_VALUE(v, 1) OVER (ORDER BY id) FROM t",
        "SELECT NTH_VALUE(v) OVER (ORDER BY id) FROM t",
        "SELECT NTILE(2) OVER (ORDER BY id ROWS UNBOUNDED PRECEDING) FROM t",
        "SELECT NTILE(2) IGNORE NULLS OVER (ORDER BY id) FROM t",
        "SELECT FIRST_VALUE(nope) OVER (ORDER BY id) FROM t",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[Value::Int(2)]);
        tx.rollback().unwrap();
        assert!(result.is_err(), "{sql}");
    }
}

#[test]
fn case_like_and_scalar_functions_follow_sql_semantics() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE w (id INTEGER PRIMARY KEY, name TEXT, n INTEGER, d DECIMAL(10, 2), secret TEXT)",
        &[],
    );
    run(
        &db,
        "INSERT INTO w VALUES (1, 'Alpha', 0, 12.50, 's'), (2, 'beta_x', 4, -2.45, 's'), \
         (3, '  gamma 50% ', -9, 0.05, 's'), (4, NULL, NULL, NULL, 's')",
        &[],
    );
    let column = |expression: &str| -> Vec<Value> {
        run(
            &db,
            &format!("SELECT {expression} AS c FROM w ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
    };
    let text = |value: &str| Value::Text(value.into());
    let dec = |coefficient: i128, scale| Value::Decimal { coefficient, scale };
    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };

    // CASE takes the first branch that holds and evaluates nothing else: dividing by n
    // is harmless on the row where n is zero, and fails once that row can reach it.
    assert_eq!(
        column("CASE WHEN n = 0 THEN 0 WHEN n IS NULL THEN -1 ELSE 36 / n END"),
        [Value::Int(0), Value::Int(9), Value::Int(-4), Value::Int(-1)]
    );
    assert!(matches!(
        fails("SELECT CASE WHEN n IS NULL THEN -1 ELSE 36 / n END FROM w"),
        Error::Validation(_)
    ));
    // Simple CASE compares with `=`, so a NULL operand matches no branch; no ELSE is NULL.
    assert_eq!(
        column("CASE n WHEN 0 THEN 'zero' WHEN 4 THEN 'four' END"),
        [text("zero"), text("four"), Value::Null, Value::Null]
    );
    assert_eq!(
        run(
            &db,
            "SELECT CASE WHEN n > 0 THEN 'pos' ELSE 'rest' END AS k, COUNT(*) AS c, \
             SUM(CASE WHEN d > 0 THEN 1 ELSE 0 END) AS p FROM w \
             WHERE CASE WHEN id = 4 THEN FALSE ELSE TRUE END \
             GROUP BY CASE WHEN n > 0 THEN 'pos' ELSE 'rest' END ORDER BY k",
            &[]
        )
        .rows,
        [
            [text("pos"), Value::Int(1), Value::Int(0)],
            [text("rest"), Value::Int(2), Value::Int(2)]
        ]
    );
    assert!(matches!(
        fails("SELECT CASE WHEN n THEN 1 END FROM w"),
        Error::Validation(_)
    ));

    // LIKE: `%` any run, `_` one character, case-sensitive; NULL stays NULL.
    let ids = |predicate: &str| -> Vec<Value> {
        run(
            &db,
            &format!("SELECT id FROM w WHERE {predicate} ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
    };
    assert_eq!(ids("name LIKE '%a'"), [Value::Int(1)]);
    assert_eq!(ids("name LIKE 'a%'"), Vec::<Value>::new());
    assert_eq!(ids("name ILIKE 'a%'"), [Value::Int(1)]);
    assert_eq!(ids("name NOT LIKE '%a'"), [Value::Int(2), Value::Int(3)]);
    assert_eq!(ids("name LIKE 'beta_x'"), [Value::Int(2)]);
    assert_eq!(ids("name LIKE 'beta!_x' ESCAPE '!'"), [Value::Int(2)]);
    assert_eq!(ids("name LIKE '%50!%%' ESCAPE '!'"), [Value::Int(3)]);
    assert_eq!(ids("name LIKE '%50!_%' ESCAPE '!'"), Vec::<Value>::new());

    // Text functions in their SQL spellings.
    assert_eq!(
        column("name || '!'"),
        [
            text("Alpha!"),
            text("beta_x!"),
            text("  gamma 50% !"),
            Value::Null
        ]
    );
    assert_eq!(
        column("CONCAT(name, '-', CAST(n AS TEXT))"),
        [
            text("Alpha-0"),
            text("beta_x-4"),
            text("  gamma 50% --9"),
            text("-")
        ]
    );
    assert_eq!(
        column("SUBSTRING(name FROM 2 FOR 3)"),
        [text("lph"), text("eta"), text(" ga"), Value::Null]
    );
    assert_eq!(column("SUBSTRING(name, 5)")[..2], [text("a"), text("_x")]);
    assert_eq!(column("TRIM(name)")[2], text("gamma 50%"));
    assert_eq!(column("TRIM(LEADING ' ' FROM name)")[2], text("gamma 50% "));
    assert_eq!(
        column("TRIM(TRAILING ' %' FROM name)")[2],
        text("  gamma 50")
    );
    assert_eq!(column("TRIM(BOTH 'Aa' FROM name)")[0], text("lph"));
    assert_eq!(column("REPLACE(name, 'a', 'A')")[1], text("betA_x"));
    assert_eq!(
        column("POSITION('a' IN name)"),
        [Value::Int(5), Value::Int(4), Value::Int(4), Value::Null]
    );
    assert_eq!(
        run(
            &db,
            "SELECT UPPER(SUBSTRING(name, 1, 1)) || LOWER(SUBSTRING(name, 2)) AS c FROM w WHERE id = 2",
            &[]
        )
        .rows,
        [[text("Beta_x")]]
    );

    // Numeric functions are exact; rounding is half away from zero.
    assert_eq!(
        column("ABS(n)"),
        [Value::Int(0), Value::Int(4), Value::Int(9), Value::Null]
    );
    assert_eq!(
        column("ROUND(d, 1)"),
        [dec(125, 1), dec(-25, 1), dec(1, 1), Value::Null]
    );
    assert_eq!(column("ROUND(d)")[..3], [dec(13, 0), dec(-2, 0), dec(0, 0)]);
    assert_eq!(column("FLOOR(d)")[..3], [dec(12, 0), dec(-3, 0), dec(0, 0)]);
    assert_eq!(column("CEIL(d)")[..3], [dec(13, 0), dec(-2, 0), dec(1, 0)]);
    assert_eq!(
        column("SIGN(d)"),
        [Value::Int(1), Value::Int(-1), Value::Int(1), Value::Null]
    );
    assert_eq!(
        column("NULLIF(n, 0)"),
        [Value::Null, Value::Int(4), Value::Int(-9), Value::Null]
    );
    // The usual guard against division by zero.
    assert_eq!(
        column("36 / NULLIF(n, 0)")[..2],
        [Value::Null, Value::Int(9)]
    );

    for sql in [
        "SELECT name || n FROM w",
        "SELECT SUBSTRING(name, 1, -1) FROM w",
        "SELECT name LIKE 'a' ESCAPE 'ab' FROM w",
        "SELECT n LIKE '1' FROM w WHERE id = 1",
        "SELECT ABS(name) FROM w WHERE id = 1",
        "SELECT ROUND(d, 99) FROM w WHERE id = 3",
    ] {
        assert!(matches!(fails(sql), Error::Validation(_)), "{sql}");
    }
    for sql in [
        "SELECT name LIKE ANY (SELECT name FROM products) FROM w",
        "SELECT name SIMILAR TO '(' FROM w",
        "SELECT name ~ '[' FROM w",
        "SELECT FLOOR(d TO DAY) FROM w",
        "SELECT SOUNDEX(name) FROM w",
    ] {
        fails(sql);
    }

    // A denied field stays denied inside CASE, LIKE and a function, taken or not.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "reader",
            "catalog",
            "w",
            AccessPolicy {
                read: true,
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("scalar-grant").unwrap();
    for sql in [
        "SELECT CASE WHEN FALSE THEN secret ELSE 'x' END FROM w",
        "SELECT id FROM w WHERE secret LIKE 's%'",
        "SELECT TRIM(secret) FROM w",
    ] {
        let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
        assert_eq!(
            execute(&mut tx, sql, &[]).unwrap_err(),
            Error::Denied,
            "{sql}"
        );
    }
    let mut tx = db.begin(&db.session("reader", "catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT CASE WHEN n > 0 THEN name ELSE 'x' END AS c FROM w WHERE id = 2",
            &[]
        )
        .unwrap()
        .rows,
        [[text("beta_x")]]
    );
}

#[test]
fn named_windows_distribution_ranks_and_peer_frames_match_hand_computed_values() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, g INTEGER, v INTEGER)",
        &[],
    );
    // Group 1 ordered by v: 10, then the peers 20 and 20, then 50; group 2: 7 and 8.
    run(
        &db,
        "INSERT INTO t VALUES (1, 1, 10), (2, 1, 20), (3, 1, 20), (4, 1, 50), (5, 2, 7), (6, 2, 8)",
        &[],
    );
    let column = |expression: &str, tail: &str| -> Vec<Value> {
        run(
            &db,
            &format!("SELECT {expression} AS c FROM t {tail} ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
    };
    let ints = |values: &[i64]| -> Vec<Value> { values.iter().map(|n| Value::Int(*n)).collect() };
    let floats =
        |values: &[f64]| -> Vec<Value> { values.iter().map(|f| Value::Float(*f)).collect() };
    let by_v = "OVER (PARTITION BY g ORDER BY v";

    // A named window is the window written in place.
    for function in ["SUM(v)", "RANK()", "LAST_VALUE(id)"] {
        assert_eq!(
            column(
                &format!("{function} OVER w"),
                "WINDOW w AS (PARTITION BY g ORDER BY v)"
            ),
            column(&format!("{function} {by_v})"), ""),
            "{function}"
        );
    }
    assert_eq!(
        run(
            &db,
            "SELECT ROW_NUMBER() OVER a AS x, SUM(v) OVER b AS y FROM t \
             WINDOW a AS (ORDER BY id DESC), b AS (PARTITION BY g) ORDER BY id",
            &[]
        )
        .rows[0],
        [Value::Int(6), Value::Int(100)]
    );

    // PERCENT_RANK is (rank - 1) / (rows - 1); CUME_DIST is rows through the last peer
    // over rows. A one-row partition ranks 0 and distributes 1.
    assert_eq!(
        column(&format!("PERCENT_RANK() {by_v})"), ""),
        floats(&[0.0, 1.0 / 3.0, 1.0 / 3.0, 1.0, 0.0, 1.0])
    );
    assert_eq!(
        column(&format!("CUME_DIST() {by_v})"), ""),
        floats(&[0.25, 0.75, 0.75, 1.0, 0.5, 1.0])
    );
    assert_eq!(
        column("PERCENT_RANK() OVER (PARTITION BY id ORDER BY v)", ""),
        floats(&[0.0; 6])
    );
    assert_eq!(
        column("CUME_DIST() OVER (PARTITION BY id ORDER BY v)", ""),
        floats(&[1.0; 6])
    );

    // RANGE frames: CURRENT ROW is the whole peer group. The first is the default frame.
    assert_eq!(
        column(&format!("SUM(v) {by_v} RANGE UNBOUNDED PRECEDING)"), ""),
        column(&format!("SUM(v) {by_v})"), "")
    );
    assert_eq!(
        column(
            &format!("SUM(v) {by_v} RANGE BETWEEN CURRENT ROW AND CURRENT ROW)"),
            ""
        ),
        ints(&[10, 40, 40, 50, 7, 8])
    );
    assert_eq!(
        column(
            &format!("SUM(v) {by_v} RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING)"),
            ""
        ),
        ints(&[100, 90, 90, 50, 15, 8])
    );
    // ROWS counts rows where RANGE and GROUPS count peers: ids 2 and 3 differ only here.
    assert_eq!(
        column(
            &format!("SUM(v) {by_v}, id ROWS BETWEEN CURRENT ROW AND CURRENT ROW)"),
            ""
        ),
        ints(&[10, 20, 20, 50, 7, 8])
    );
    // GROUPS frames count peer groups and stop at the partition's edges.
    assert_eq!(
        column(
            &format!("SUM(v) {by_v} GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW)"),
            ""
        ),
        ints(&[10, 50, 50, 90, 7, 15])
    );
    assert_eq!(
        column(
            &format!("COUNT(*) {by_v} GROUPS BETWEEN 1 FOLLOWING AND 5 FOLLOWING)"),
            ""
        ),
        ints(&[3, 1, 1, 0, 1, 0])
    );
    assert_eq!(
        column(
            &format!("FIRST_VALUE(id) {by_v} GROUPS BETWEEN 1 PRECEDING AND 1 PRECEDING)"),
            ""
        ),
        [
            Value::Null,
            Value::Int(1),
            Value::Int(1),
            Value::Int(2),
            Value::Null,
            Value::Int(5)
        ]
    );
    assert_eq!(
        column(
            &format!("SUM(v) {by_v} GROUPS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)"),
            ""
        ),
        ints(&[100, 100, 100, 100, 15, 15])
    );

    for sql in [
        "SELECT SUM(v) OVER nope FROM t",
        "SELECT SUM(v) OVER w FROM t WINDOW w AS (ORDER BY id), w AS (ORDER BY v)",
        "SELECT SUM(v) OVER (w PARTITION BY id) FROM t WINDOW w AS (PARTITION BY g)",
        "SELECT SUM(v) OVER w FROM t WINDOW w AS (ORDER BY nope)",
        "SELECT SUM(v) OVER (ORDER BY v, id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "SELECT SUM(v) OVER (PARTITION BY g RANGE BETWEEN CURRENT ROW AND 5 FOLLOWING) FROM t",
        "SELECT SUM(v) OVER (PARTITION BY g GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "SELECT SUM(v) OVER (ORDER BY v GROUPS BETWEEN 1 FOLLOWING AND 1 PRECEDING) FROM t",
        "SELECT PERCENT_RANK(v) OVER (ORDER BY v) FROM t",
        "SELECT CUME_DIST() OVER (ORDER BY v ROWS UNBOUNDED PRECEDING) FROM t",
        "SELECT id FROM t WHERE SUM(v) OVER w > 1 WINDOW w AS (ORDER BY id)",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        assert!(result.is_err(), "{sql}");
    }
}

#[test]
fn rollup_cube_and_grouping_sets_equal_the_union_of_their_groupings() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, a INTEGER, b INTEGER, v INTEGER)",
        &[],
    );
    // b is NULL in one row, so a NULL key from the data sits beside NULLs from rollup.
    run(
        &db,
        "INSERT INTO t VALUES (1, 1, 1, 10), (2, 1, 2, 20), (3, 2, 1, 30), (4, 2, NULL, 40)",
        &[],
    );
    let rows = |sql: &str| -> Vec<Vec<Option<i64>>> {
        let mut rows: Vec<Vec<Option<i64>>> = run(&db, sql, &[])
            .rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Int(n) => Some(n),
                        Value::Null => None,
                        other => panic!("integer or NULL, got {other:?}"),
                    })
                    .collect()
            })
            .collect();
        rows.sort();
        rows
    };
    let by_ab = "SELECT a, b, SUM(v) AS s FROM t GROUP BY a, b";
    let by_a = "SELECT a, NULL AS b, SUM(v) AS s FROM t GROUP BY a";
    let by_b = "SELECT NULL AS a, b, SUM(v) AS s FROM t GROUP BY b";
    let total = "SELECT NULL AS a, NULL AS b, SUM(v) AS s FROM t";
    let union = |parts: &[&str]| rows(&parts.join(" UNION ALL "));
    let n = None::<i64>;

    let rollup = rows("SELECT a, b, SUM(v) AS s FROM t GROUP BY ROLLUP (a, b)");
    assert_eq!(
        rollup,
        vec![
            vec![n, n, Some(100)],
            vec![Some(1), n, Some(30)],
            vec![Some(1), Some(1), Some(10)],
            vec![Some(1), Some(2), Some(20)],
            vec![Some(2), n, Some(40)],
            vec![Some(2), n, Some(70)],
            vec![Some(2), Some(1), Some(30)],
        ]
    );
    assert_eq!(rollup, union(&[by_ab, by_a, total]));
    assert_eq!(
        rows("SELECT a, b, SUM(v) AS s FROM t GROUP BY CUBE (a, b)"),
        union(&[by_ab, by_a, by_b, total])
    );
    assert_eq!(
        rows("SELECT a, b, SUM(v) AS s FROM t GROUP BY GROUPING SETS ((a), (b), ())"),
        union(&[by_a, by_b, total])
    );
    assert_eq!(
        rows("SELECT a, b, SUM(v) AS s FROM t GROUP BY GROUPING SETS ((a, b))"),
        rows(by_ab)
    );
    // A plain key beside ROLLUP is in every set.
    assert_eq!(
        rows("SELECT a, b, SUM(v) AS s FROM t GROUP BY a, ROLLUP (b)"),
        union(&[by_ab, by_a])
    );
    // HAVING and windows see the rows of every set.
    assert_eq!(
        rows("SELECT a, b, SUM(v) AS s FROM t GROUP BY ROLLUP (a, b) HAVING SUM(v) > 50"),
        vec![vec![n, n, Some(100)], vec![Some(2), n, Some(70)]]
    );
    assert_eq!(
        rows(
            "SELECT SUM(v) AS s, RANK() OVER (ORDER BY SUM(v) DESC) AS r FROM t \
             GROUP BY ROLLUP (a)"
        ),
        vec![
            vec![Some(30), Some(3)],
            vec![Some(70), Some(2)],
            vec![Some(100), Some(1)]
        ]
    );
    // The empty set yields its one row even when no row passes WHERE.
    assert_eq!(
        rows("SELECT a, COUNT(*) AS c FROM t WHERE id > 100 GROUP BY ROLLUP (a)"),
        vec![vec![n, Some(0)]]
    );
    assert_eq!(
        rows("SELECT COUNT(*) AS c FROM t GROUP BY GROUPING SETS (())"),
        vec![vec![Some(4)]]
    );

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    assert!(matches!(
        fails("SELECT a, v FROM t GROUP BY ROLLUP (a)"),
        Error::Validation(_)
    ));
    assert!(matches!(
        fails("SELECT COUNT(*) FROM t GROUP BY CUBE (id, a, b, v, id + 1, a + 1, b + 1)"),
        Error::ResourceLimit(_)
    ));
    assert!(matches!(
        fails("SELECT COUNT(*) FROM t GROUP BY CUBE (id, a, b, v), CUBE (id + 1, a + 1, b + 1)"),
        Error::ResourceLimit(_)
    ));
    fails("SELECT COUNT(*) FROM t GROUP BY ROLLUP (nope)");
    // GROUPING tells a rolled-up key from a NULL in the data: a = 2 has both.
    assert_eq!(
        rows(
            "SELECT a, b, GROUPING(a) AS ga, GROUPING(b) AS gb, SUM(v) AS s FROM t \
             GROUP BY ROLLUP (a, b) HAVING a = 2 OR GROUPING(a) = 1"
        ),
        vec![
            vec![n, n, Some(1), Some(1), Some(100)],
            vec![Some(2), n, Some(0), Some(0), Some(40)],
            vec![Some(2), n, Some(0), Some(1), Some(70)],
            vec![Some(2), Some(1), Some(0), Some(0), Some(30)],
        ]
    );
    assert_eq!(
        rows(
            "SELECT CASE WHEN GROUPING(a) = 1 THEN -1 ELSE a END AS k, COUNT(*) AS c FROM t \
             GROUP BY CUBE (a) ORDER BY GROUPING(a), a"
        ),
        vec![
            vec![Some(-1), Some(4)],
            vec![Some(1), Some(2)],
            vec![Some(2), Some(2)]
        ]
    );
    // Without grouping sets no key is ever rolled up.
    assert_eq!(
        rows("SELECT a, GROUPING(a) AS g FROM t GROUP BY a"),
        vec![vec![Some(1), Some(0)], vec![Some(2), Some(0)]]
    );
    assert!(matches!(
        fails("SELECT GROUPING(v) FROM t GROUP BY ROLLUP (a)"),
        Error::Validation(_)
    ));
    fails("SELECT GROUPING(a, b) FROM t GROUP BY ROLLUP (a, b)");
    fails("SELECT GROUPING(a) FROM t");
}

#[test]
fn text_function_work_is_charged_before_it_is_done() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER)",
        &[],
    );
    run(&db, "INSERT INTO t VALUES (1, 0)", &[]);
    // A pattern of 501 tokens over two million characters is about a billion steps;
    // it is refused from the work budget before any matching, the small one is not.
    let pattern = Value::Text(format!("{}b", "%a".repeat(250)));
    let attempt = |length: usize| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(
            &mut tx,
            "SELECT $1 LIKE $2 AS m FROM t",
            &[Value::Text("a".repeat(length)), pattern.clone()],
        );
        tx.rollback().unwrap();
        result
    };
    assert_eq!(attempt(2_000).unwrap().rows, [[Value::Bool(false)]]);
    assert!(matches!(attempt(2_000_000), Err(Error::ResourceLimit(_))));
    // REPLACE is charged for the result it could build: text times replacement.
    let replace = |length: usize| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(
            &mut tx,
            "SELECT LENGTH(REPLACE($1, 'a', $2)) AS m FROM t",
            &[
                Value::Text("b".repeat(length)),
                Value::Text("c".repeat(1_000)),
            ],
        );
        tx.rollback().unwrap();
        result
    };
    assert_eq!(replace(700).unwrap().rows, [[Value::Int(700)]]);
    assert!(matches!(replace(700_000), Err(Error::ResourceLimit(_))));

    // Compiling a regular expression is charged whatever the text, once per distinct
    // pattern: one pattern over many rows is cheap, a different pattern per row is not.
    run(
        &db,
        "CREATE TABLE patterns (id INTEGER PRIMARY KEY, p TEXT)",
        &[],
    );
    let values: Vec<String> = (0..700).map(|id| format!("({id}, 'x{id}')")).collect();
    run(
        &db,
        &format!("INSERT INTO patterns VALUES {}", values.join(", ")),
        &[],
    );
    let matching = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result
    };
    assert_eq!(
        matching("SELECT COUNT(*) AS c FROM patterns WHERE p ~ '^x[0-9]+$'")
            .unwrap()
            .rows,
        [[Value::Int(700)]]
    );
    assert_eq!(
        matching(
            "SELECT COUNT(*) AS c FROM (SELECT p FROM patterns WHERE id < 100) d WHERE 'x5' ~ d.p"
        )
        .unwrap()
        .rows,
        [[Value::Int(1)]]
    );
    assert!(matches!(
        matching("SELECT COUNT(*) AS c FROM patterns WHERE '' ~ p"),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn ignore_nulls_range_offsets_and_extended_windows_match_hand_computed_values() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, g INTEGER, v INTEGER, n INTEGER, label TEXT)",
        &[],
    );
    // v is NULL on rows 2 and 4; n is the RANGE key with gaps and one NULL.
    run(
        &db,
        "INSERT INTO t VALUES (1, 1, 10, 1, 'a'), (2, 1, NULL, 2, 'b'), (3, 1, 30, 4, 'c'), \
         (4, 2, NULL, 7, 'd'), (5, 2, 50, NULL, 'e')",
        &[],
    );
    let column = |expression: &str, tail: &str| -> Vec<Option<i64>> {
        run(
            &db,
            &format!("SELECT {expression} AS c FROM t {tail} ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| match row.remove(0) {
            Value::Int(n) => Some(n),
            Value::Null => None,
            other => panic!("integer or NULL, got {other:?}"),
        })
        .collect()
    };
    let n = None::<i64>;

    // IGNORE NULLS counts only rows whose argument is not NULL.
    assert_eq!(
        column("LAG(v) IGNORE NULLS OVER (ORDER BY id)", ""),
        [n, Some(10), Some(10), Some(30), Some(30)]
    );
    assert_eq!(
        column("LEAD(v) IGNORE NULLS OVER (ORDER BY id)", ""),
        [Some(30), Some(30), Some(50), Some(50), n]
    );
    assert_eq!(
        column("LAG(v, 2) IGNORE NULLS OVER (ORDER BY id)", ""),
        [n, n, n, Some(10), Some(10)]
    );
    assert_eq!(
        column("LAG(v, 1, -1) IGNORE NULLS OVER (ORDER BY id)", "")[0],
        Some(-1)
    );
    assert_eq!(
        column("LAST_VALUE(v) IGNORE NULLS OVER (ORDER BY id)", ""),
        [Some(10), Some(10), Some(30), Some(30), Some(50)]
    );
    assert_eq!(
        column(
            "FIRST_VALUE(v) IGNORE NULLS OVER (ORDER BY id \
             ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING)",
            ""
        ),
        [Some(30), Some(30), Some(50), Some(50), n]
    );
    assert_eq!(
        column(
            "NTH_VALUE(v, 2) IGNORE NULLS OVER (ORDER BY id \
             ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)",
            ""
        ),
        [Some(30); 5]
    );
    // RESPECT NULLS is the default.
    assert_eq!(
        column("LAG(v) RESPECT NULLS OVER (ORDER BY id)", ""),
        column("LAG(v) OVER (ORDER BY id)", "")
    );
    assert_eq!(
        column("LAG(v) OVER (ORDER BY id)", ""),
        [n, Some(10), n, Some(30), n]
    );

    // RANGE offsets are distances in the ordering key: keys 1, 2, 4, 7 and NULL.
    assert_eq!(
        column(
            "SUM(id) OVER (ORDER BY n RANGE BETWEEN 2 PRECEDING AND CURRENT ROW)",
            ""
        ),
        [Some(1), Some(3), Some(5), Some(4), Some(5)]
    );
    assert_eq!(
        column(
            "COUNT(*) OVER (ORDER BY n RANGE BETWEEN 1 FOLLOWING AND 3 FOLLOWING)",
            ""
        ),
        [Some(2), Some(1), Some(1), Some(0), Some(1)]
    );
    // Descending, PRECEDING means larger keys.
    assert_eq!(
        column(
            "SUM(id) OVER (ORDER BY n DESC RANGE BETWEEN 2 PRECEDING AND CURRENT ROW)",
            ""
        ),
        [Some(3), Some(5), Some(3), Some(4), Some(5)]
    );
    // The NULL key is last ascending, so its frame from the partition start is everything.
    assert_eq!(
        column(
            "SUM(id) OVER (ORDER BY n RANGE BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING)",
            ""
        ),
        [n, Some(1), Some(3), Some(6), Some(15)]
    );
    // With consecutive keys a RANGE offset frame is the ROWS frame.
    assert_eq!(
        column(
            "SUM(id) OVER (ORDER BY id RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING)",
            ""
        ),
        column(
            "SUM(id) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)",
            ""
        )
    );

    // A window may extend a named one with an ordering and a frame.
    assert_eq!(
        column(
            "SUM(id) OVER (w ORDER BY id)",
            "WINDOW w AS (PARTITION BY g)"
        ),
        column("SUM(id) OVER (PARTITION BY g ORDER BY id)", "")
    );
    assert_eq!(
        column(
            "SUM(id) OVER (w ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)",
            "WINDOW w AS (PARTITION BY g ORDER BY id)"
        ),
        column(
            "SUM(id) OVER (PARTITION BY g ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)",
            ""
        )
    );

    for sql in [
        "SELECT SUM(v) IGNORE NULLS OVER (ORDER BY id) FROM t",
        "SELECT RANK() IGNORE NULLS OVER (ORDER BY id) FROM t",
        "SELECT SUM(id) OVER (ORDER BY n, id RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "SELECT SUM(id) OVER (RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "SELECT SUM(id) OVER (ORDER BY label RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "SELECT SUM(id) OVER (w PARTITION BY id) FROM t WINDOW w AS (ORDER BY id)",
        "SELECT SUM(id) OVER (w ORDER BY v) FROM t WINDOW w AS (ORDER BY id)",
        "SELECT SUM(id) OVER (w ORDER BY id) FROM t WINDOW w AS (PARTITION BY g ROWS UNBOUNDED PRECEDING)",
        "SELECT SUM(id) OVER (w ORDER BY id) FROM t WINDOW w AS (x), x AS (PARTITION BY g)",
        "SELECT SUM(id) OVER (nope ORDER BY id) FROM t",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        assert!(result.is_err(), "{sql}");
    }

    // More scalars through SQL; COALESCE stops at its first value that is not NULL.
    let one = |expression: &str, id: i64| -> Value {
        run(
            &db,
            &format!("SELECT {expression} AS c FROM t WHERE id = {id}"),
            &[],
        )
        .rows
        .remove(0)
        .remove(0)
    };
    assert_eq!(one("COALESCE(v, 1 / 0)", 1), Value::Int(10));
    assert_eq!(one("COALESCE(v, n, 1 / 0)", 2), Value::Int(2));
    assert_eq!(one("COALESCE(v, CAST(NULL AS INTEGER))", 2), Value::Null);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(
            &mut tx,
            "SELECT COALESCE(v, 1 / 0) FROM t WHERE id = 2",
            &[]
        ),
        Err(Error::Validation(_))
    ));
    tx.rollback().unwrap();
    assert_eq!(one("GREATEST(v, n, 3)", 2), Value::Int(3));
    assert_eq!(one("LEAST(v, n, 3)", 1), Value::Int(1));
    assert_eq!(
        one(
            "LPAD(CAST(id AS TEXT), 3, '0') || '-' || RIGHT('label', 2)",
            3
        ),
        Value::Text("003-el".into())
    );
    assert_eq!(
        one("SPLIT_PART('a,b,c', ',', n)", 2),
        Value::Text("b".into())
    );
    assert_eq!(
        one("REVERSE(LEFT('abcdef', 3))", 1),
        Value::Text("cba".into())
    );
    assert_eq!(one("POWER(n, 2)", 3), Value::Float(16.0));
    assert_eq!(one("SQRT(n)", 3), Value::Float(2.0));
    assert_eq!(one("SQRT(v)", 2), Value::Null);
}

#[test]
fn correlated_subqueries_of_grouped_queries_run_once_per_group_on_group_keys() {
    let (_directory, db) = database();
    for sql in [
        "CREATE TABLE t (id INTEGER PRIMARY KEY, g INTEGER, v INTEGER)",
        "CREATE TABLE u (id INTEGER PRIMARY KEY, k INTEGER, w INTEGER)",
        "INSERT INTO t VALUES (1, 1, 10), (2, 1, 20), (3, 2, 30)",
        "INSERT INTO u VALUES (1, 1, 100), (2, 1, 5), (3, 2, 7), (4, 3, 9)",
    ] {
        run(&db, sql, &[]);
    }
    let rows = |sql: &str| run(&db, sql, &[]).rows;
    let int = Value::Int;

    let grouped = rows(
        "SELECT g, SUM(v) AS s, (SELECT MAX(w) FROM u WHERE u.k = t.g) AS m FROM t \
         GROUP BY g ORDER BY g",
    );
    assert_eq!(
        grouped,
        [[int(1), int(30), int(100)], [int(2), int(30), int(7)]]
    );
    // The same answer as grouping first and correlating on the grouped rows.
    assert_eq!(
        grouped,
        rows(
            "SELECT d.g, d.s, (SELECT MAX(w) FROM u WHERE u.k = d.g) AS m \
             FROM (SELECT g, SUM(v) AS s FROM t GROUP BY g) d ORDER BY d.g"
        )
    );
    assert_eq!(
        rows(
            "SELECT g, EXISTS (SELECT 1 FROM u WHERE u.k = t.g AND w > 50) AS e FROM t \
             GROUP BY g ORDER BY g"
        ),
        [[int(1), Value::Bool(true)], [int(2), Value::Bool(false)]]
    );
    // In HAVING and ORDER BY, and with an aggregate as the IN operand.
    assert_eq!(
        rows("SELECT g FROM t GROUP BY g HAVING (SELECT COUNT(*) FROM u WHERE u.k = t.g) > 1"),
        [[int(1)]]
    );
    assert_eq!(
        rows(
            "SELECT g FROM t GROUP BY g \
             ORDER BY (SELECT MIN(w) FROM u WHERE u.k = t.g) DESC"
        ),
        [[int(2)], [int(1)]]
    );
    assert_eq!(
        rows(
            "SELECT g, SUM(v) IN (SELECT w + 23 FROM u WHERE u.k = t.g) AS hit FROM t \
             GROUP BY g ORDER BY g"
        ),
        [[int(1), Value::Bool(false)], [int(2), Value::Bool(true)]]
    );
    // A correlated subquery in WHERE still runs per row, before grouping.
    assert_eq!(
        rows(
            "SELECT g, COUNT(*) AS c FROM t WHERE v > (SELECT MIN(w) FROM u WHERE u.k = t.g) \
             GROUP BY g ORDER BY g"
        ),
        [[int(1), int(2)], [int(2), int(1)]]
    );

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    // Per group there is no single value of a column that is not a GROUP BY key.
    for sql in [
        "SELECT g, (SELECT MAX(w) FROM u WHERE u.k = t.v) FROM t GROUP BY g",
        "SELECT g, (SELECT MAX(w) FROM u WHERE u.k = t.g AND u.w > t.id) FROM t GROUP BY g",
        "SELECT g, v IN (SELECT w FROM u WHERE u.k = t.g) FROM t GROUP BY g",
        "SELECT SUM(v), (SELECT MAX(w) FROM u WHERE u.k = t.g) FROM t",
        "SELECT g + 1, (SELECT MAX(w) FROM u WHERE u.k = t.g) FROM t GROUP BY g + 1",
    ] {
        assert!(matches!(fails(sql), Error::Validation(_)), "{sql}");
    }
    // With grouping sets the subquery runs per output row, and a key the row's set
    // leaves out is NULL for it as it is in the row.
    assert_eq!(
        rows(
            "SELECT g, SUM(v) AS s, (SELECT MAX(w) FROM u WHERE u.k = t.g) AS m, \
             (SELECT COUNT(*) FROM u WHERE u.k = t.g OR t.g IS NULL) AS c FROM t \
             GROUP BY ROLLUP (g) ORDER BY s, g"
        ),
        [
            [int(1), int(30), int(100), int(2)],
            [int(2), int(30), int(7), int(1)],
            [Value::Null, int(60), Value::Null, int(4)],
        ]
    );
    assert!(matches!(
        fails("SELECT g, (SELECT MAX(w) FROM u WHERE u.k = t.v) FROM t GROUP BY ROLLUP (g)"),
        Error::Validation(_)
    ));
}

#[test]
fn regular_expressions_the_clock_and_null_text_follow_sql() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE w (id INTEGER PRIMARY KEY, name TEXT)",
        &[],
    );
    run(
        &db,
        "INSERT INTO w VALUES (1, 'order-123'), (2, 'Order-9'), (3, 'misc'), (4, NULL)",
        &[],
    );
    let ids = |predicate: &str| -> Vec<Value> {
        run(
            &db,
            &format!("SELECT id FROM w WHERE {predicate} ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
    };
    let int = Value::Int;
    // `~` finds a match anywhere, `~*` ignores case, `!~` negates; NULL matches nothing.
    assert_eq!(ids(r"name ~ '^order-\d+$'"), [int(1)]);
    assert_eq!(ids(r"name ~* '^order-\d+$'"), [int(1), int(2)]);
    assert_eq!(ids("name !~ 'order'"), [int(2), int(3)]);
    assert_eq!(ids("name !~* 'order'"), [int(3)]);
    assert_eq!(ids("REGEXP_LIKE(name, 'ORDER', 'i')"), [int(1), int(2)]);
    // SIMILAR TO matches the whole text.
    assert_eq!(ids("name SIMILAR TO '(o|O)rder-[0-9]+'"), [int(1), int(2)]);
    assert_eq!(ids("name SIMILAR TO 'order'"), Vec::<Value>::new());
    assert_eq!(ids("name NOT SIMILAR TO '%-%'"), [int(3)]);
    assert_eq!(ids("name SIMILAR TO 'order!-1__' ESCAPE '!'"), [int(1)]);

    // LOWER, UPPER and LENGTH of NULL are NULL.
    assert_eq!(
        run(
            &db,
            "SELECT LOWER(name), UPPER(name), LENGTH(name) FROM w WHERE id = 4",
            &[]
        )
        .rows,
        [[Value::Null, Value::Null, Value::Null]]
    );
    assert_eq!(ids("LENGTH(name) > 4"), [int(1), int(2)]);
    // So a CHECK on them accepts NULL, like any CHECK whose result is unknown.
    run(
        &db,
        "CREATE TABLE named (id INTEGER PRIMARY KEY, name TEXT CHECK (LENGTH(name) > 0))",
        &[],
    );
    run(&db, "INSERT INTO named VALUES (1, 'a'), (2, NULL)", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, "INSERT INTO named VALUES (3, '')", &[]).is_err());
    tx.rollback().unwrap();

    // NOW() is one instant for the whole transaction, after this test was written.
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    let first = execute(
        &mut tx,
        "SELECT NOW() AS a, CURRENT_TIMESTAMP AS b, NOW() > TIMESTAMP '2026-01-01' AS later, \
         EXTRACT(YEAR FROM NOW()) >= 2026 AS year FROM w",
        &[],
    )
    .unwrap()
    .rows;
    let Value::Timestamp(at) = first[0][0] else {
        panic!("NOW() is a timestamp, got {:?}", first[0][0]);
    };
    for row in &first {
        assert_eq!(
            row,
            &[
                Value::Timestamp(at),
                Value::Timestamp(at),
                Value::Bool(true),
                Value::Bool(true)
            ]
        );
    }
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(
        execute(&mut tx, "SELECT NOW() AS a FROM w WHERE id = 1", &[])
            .unwrap()
            .rows,
        [[Value::Timestamp(at)]]
    );
    tx.rollback().unwrap();
    // A later transaction sees a later clock.
    let later = run(&db, "SELECT NOW() AS a FROM w WHERE id = 1", &[]).rows;
    assert!(matches!(later[0][0], Value::Timestamp(next) if next > at));

    // The clock is usable in a CHECK constraint and in stored values.
    run(
        &db,
        "CREATE TABLE seen (id INTEGER PRIMARY KEY, at TIMESTAMP CHECK (at <= NOW()))",
        &[],
    );
    run(
        &db,
        "INSERT INTO seen VALUES (1, NOW()), (2, TIMESTAMP '2020-01-01')",
        &[],
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(
        execute(
            &mut tx,
            "INSERT INTO seen VALUES (3, TIMESTAMP '9000-01-01')",
            &[]
        )
        .is_err()
    );
    tx.rollback().unwrap();
    assert_eq!(
        run(&db, "SELECT COUNT(*) AS c FROM seen WHERE at <= NOW()", &[]).rows,
        [[int(2)]]
    );

    for sql in [
        "SELECT name ~ '(' FROM w",
        "SELECT name SIMILAR TO 'a!' ESCAPE '!' FROM w",
        "SELECT REGEXP_LIKE(name, 'a', 'x') FROM w",
        "SELECT id ~ '1' FROM w",
        "SELECT NOW(1) FROM w",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        assert!(result.is_err(), "{sql}");
    }
}

#[test]
fn intervals_store_compare_and_move_timestamps_on_the_calendar() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE plan (id INTEGER PRIMARY KEY, starts TIMESTAMP, every INTERVAL)",
        &[],
    );
    run(
        &db,
        "INSERT INTO plan VALUES (1, TIMESTAMP '2026-01-31T10:00:00Z', INTERVAL '1 month'), \
         (2, TIMESTAMP '2026-11-23T00:00:00Z', INTERVAL '2' DAY), \
         (3, TIMESTAMP '2026-11-23T00:00:00Z', CAST('1 year -1 day' AS INTERVAL)), (4, NULL, NULL)",
        &[],
    );
    let column = |expression: &str| -> Vec<Value> {
        run(
            &db,
            &format!("SELECT {expression} AS c FROM plan ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
    };
    let text = |value: &str| Value::Text(value.into());
    // The stored value comes back as an interval and reads as text.
    assert_eq!(
        column("every")[..3],
        [
            Value::Interval {
                months: 1,
                micros: 0
            },
            Value::Interval {
                months: 0,
                micros: 172_800_000_000
            },
            Value::Interval {
                months: 12,
                micros: -86_400_000_000
            },
        ]
    );
    assert_eq!(
        column("CAST(every AS TEXT)"),
        [
            text("1 month"),
            text("2 days"),
            text("1 year -1 day"),
            Value::Null
        ]
    );
    // Months move on the calendar and clamp to the month's end; days are exact.
    assert_eq!(
        column("CAST(starts + every AS TEXT)"),
        [
            text("2026-02-28T10:00:00Z"),
            text("2026-11-25T00:00:00Z"),
            text("2027-11-22T00:00:00Z"),
            Value::Null
        ]
    );
    assert_eq!(
        column("CAST(starts - every AS TEXT)")[..2],
        [text("2025-12-31T10:00:00Z"), text("2026-11-21T00:00:00Z")]
    );
    // Adding then subtracting days returns; the difference of timestamps is an interval.
    assert_eq!(
        column("(starts + INTERVAL '36 hours') - starts")[1],
        Value::Interval {
            months: 0,
            micros: 129_600_000_000
        }
    );
    assert_eq!(
        column("CAST(every * 3 AS TEXT)")[..3],
        [text("3 months"), text("6 days"), text("3 years -3 days")]
    );
    assert_eq!(
        column("CAST(every + INTERVAL '1 hour' - INTERVAL '2 hours' AS TEXT)")[1],
        text("1 day 23 hours")
    );
    // Intervals compare when one part decides, in filters, ordering and equality.
    let ids = |predicate: &str| -> Vec<Value> {
        run(
            &db,
            &format!("SELECT id FROM plan WHERE {predicate} ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|mut row| row.remove(0))
        .collect()
    };
    assert_eq!(ids("every = INTERVAL '48 hours'"), [Value::Int(2)]);
    assert_eq!(
        run(
            &db,
            "SELECT d.id FROM (SELECT id, every FROM plan WHERE id = 2) d WHERE d.every > INTERVAL '1 day'",
            &[]
        )
        .rows,
        [[Value::Int(2)]]
    );
    assert_eq!(
        ids("starts + every > TIMESTAMP '2027-01-01'"),
        [Value::Int(3)]
    );
    assert_eq!(
        ids("starts > NOW() - INTERVAL '100 years'"),
        [Value::Int(1), Value::Int(2), Value::Int(3)]
    );

    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    for sql in [
        // A month against days has no fixed order.
        "SELECT id FROM plan WHERE every > INTERVAL '29 days'",
        "SELECT id FROM plan ORDER BY every",
        "SELECT INTERVAL '1 fortnight'",
        "SELECT INTERVAL '1.5 days'",
        "SELECT starts + 1 FROM plan",
        "SELECT every * every FROM plan",
        "SELECT starts + starts FROM plan WHERE id = 1",
        "SELECT TIMESTAMP '9999-12-31' + INTERVAL '300000 years'",
        "SELECT CAST(5 AS INTERVAL)",
    ] {
        assert!(matches!(fails(sql), Error::Validation(_)), "{sql}");
    }
    for sql in [
        "SELECT INTERVAL '1-2' YEAR TO MONTH",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, d INTERVAL DAY)",
        "CREATE INDEX plan_every ON plan (every)",
    ] {
        fails(sql);
    }
    // An interval has no order to key by, so it cannot be a primary key either.
    assert!(matches!(
        fails("CREATE TABLE keyed (d INTERVAL PRIMARY KEY)"),
        Error::Validation(_)
    ));
}

#[test]
fn dates_times_bytes_text_and_limited_text_work_as_column_types_and_casts() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE visit (day DATE, slot TIME, id INTEGER, code VARCHAR(4), raw BYTEA, \
         PRIMARY KEY (day, slot))",
        &[],
    );
    run(
        &db,
        "INSERT INTO visit VALUES (DATE '2026-11-23', TIME '10:15:30', 1, 'ab', CAST('\\x00ff' AS BYTEA)), \
         ('2026-11-23'::DATE, '08:00:00'::TIME, 2, 'abcd', NULL), \
         (CAST(TIMESTAMP '2024-02-29T23:59:59.5Z' AS DATE), CAST(TIMESTAMP '2024-02-29T23:59:59.5Z' AS TIME), 3, NULL, NULL)",
        &[],
    );
    let rows = |sql: &str| run(&db, sql, &[]).rows;
    let text = |value: &str| Value::Text(value.into());
    let int = Value::Int;

    // Dates and times are key columns: stored, ordered and found by key.
    assert_eq!(
        rows(
            "SELECT id, CAST(day AS TEXT) AS d, CAST(slot AS TEXT) AS s FROM visit ORDER BY day, slot"
        ),
        [
            [int(3), text("2024-02-29"), text("23:59:59.500000")],
            [int(2), text("2026-11-23"), text("08:00:00")],
            [int(1), text("2026-11-23"), text("10:15:30")],
        ]
    );
    assert_eq!(
        rows("SELECT id FROM visit WHERE day = DATE '2026-11-23' AND slot = TIME '08:00:00'"),
        [[int(2)]]
    );
    assert_eq!(
        rows("SELECT id FROM visit WHERE day > DATE '2025-01-01' AND slot < TIME '09:00:00'"),
        [[int(2)]]
    );
    run(&db, "CREATE INDEX visit_slot ON visit (slot)", &[]);
    assert_eq!(
        rows("SELECT id FROM visit WHERE slot = TIME '10:15:30'"),
        [[int(1)]]
    );
    // Arithmetic: days on a date, dates apart, date and time into a timestamp.
    assert_eq!(
        rows(
            "SELECT CAST(day + 7 AS TEXT) AS a, day - DATE '2026-11-01' AS b, \
             CAST(day + slot AS TEXT) AS c, CAST(day + INTERVAL '1 month' AS TEXT) AS d, \
             CAST(day - 1 AS TEXT) AS e FROM visit WHERE id = 1"
        ),
        [[
            text("2026-11-30"),
            int(22),
            text("2026-11-23T10:15:30Z"),
            text("2026-12-23T00:00:00Z"),
            text("2026-11-22"),
        ]]
    );
    assert_eq!(
        rows(
            "SELECT EXTRACT(YEAR FROM day) AS y, EXTRACT(DOW FROM day) AS w, \
             EXTRACT(HOUR FROM slot) AS h, EXTRACT(MICROSECONDS FROM slot) AS u FROM visit WHERE id = 3"
        ),
        [[int(2024), int(4), int(23), int(500_000)]]
    );
    assert_eq!(
        rows(
            "SELECT TO_CHAR(day, 'DD/MM/YYYY') AS a, TO_CHAR(slot, 'HH24\"h\"MI') AS b, \
             TO_CHAR(day + slot, 'YYYY-MM-DD HH24:MI:SS.MS') AS c FROM visit WHERE id = 1"
        ),
        [[
            text("23/11/2026"),
            text("10h15"),
            text("2026-11-23 10:15:30.000")
        ]]
    );
    let today = rows("SELECT CURRENT_DATE AS d, CAST(NOW() AS DATE) AS n FROM visit WHERE id = 1");
    assert_eq!(today[0][0], today[0][1]);
    assert!(matches!(today[0][0], Value::Date(days) if days > 20_000));

    // Bytes read back as hex text; limited text keeps its limit on every write.
    assert_eq!(
        rows(
            "SELECT CAST(raw AS TEXT) AS t, CAST(CAST(raw AS TEXT) AS BYTEA) = raw AS same FROM visit WHERE id = 1"
        ),
        [[text("\\x00ff"), Value::Bool(true)]]
    );
    assert_eq!(
        rows(
            "SELECT CAST(id AS VARCHAR(3)) AS a, CAST('héé' AS VARCHAR(3)) AS b FROM visit WHERE id = 1"
        ),
        [[text("1"), text("héé")]]
    );
    let fails = |sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let result = execute(&mut tx, sql, &[]);
        tx.rollback().unwrap();
        result.unwrap_err()
    };
    assert_eq!(
        fails("INSERT INTO visit VALUES (DATE '2026-01-01', TIME '00:00:00', 9, 'abcde', NULL)"),
        Error::Constraint
    );
    assert_eq!(
        fails("UPDATE visit SET code = 'toolong' WHERE id = 1"),
        Error::Constraint
    );
    for sql in [
        "SELECT CAST('abcd' AS VARCHAR(3))",
        "SELECT DATE '2026-02-30'",
        "SELECT TIME '24:00:00'",
        "SELECT CAST('00ff' AS BYTEA)",
        "SELECT day + slot + slot FROM visit",
        "SELECT slot + 1 FROM visit",
        "SELECT day > slot FROM visit",
        "SELECT EXTRACT(HOUR FROM day) FROM visit",
        "SELECT EXTRACT(YEAR FROM slot) FROM visit",
        "SELECT TO_CHAR(day, 'HH24') FROM visit",
        "SELECT TO_CHAR(day, '\"open') FROM visit",
        "SELECT DATE '9999-12-31' + 1",
    ] {
        assert!(matches!(fails(sql), Error::Validation(_)), "{sql}");
    }
    for sql in [
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, c CHAR(3))",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, c VARCHAR(0))",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, t TIME WITH TIME ZONE)",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, t TIME(7))",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, t TIMESTAMP(9))",
    ] {
        fails(sql);
    }

    // A server that has these types says so.
    let tx = db.begin(&db.admin_session("catalog")).unwrap();
    let capabilities = tx.capabilities().unwrap();
    for feature in ["interval", "date_time"] {
        assert!(
            capabilities.features.iter().any(|name| name == feature),
            "{feature}"
        );
    }
}

#[test]
fn time_arithmetic_interval_fields_regex_replace_and_names_are_exact() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE one (id INTEGER PRIMARY KEY, word TEXT)",
        &[],
    );
    run(&db, "INSERT INTO one VALUES (1, 'foo bar foo')", &[]);
    let value = |expression: &str| {
        run(&db, &format!("SELECT {expression} AS v FROM one"), &[]).rows[0][0].clone()
    };
    let text = |value: &str| Value::Text(value.into());
    let fails = |expression: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        execute(&mut tx, &format!("SELECT {expression} AS v FROM one"), &[]).is_err()
    };

    // A time moves around the clock and never leaves the day.
    for (expression, expected) in [
        ("TIME '23:30:00' + INTERVAL '45 minutes'", "00:15:00"),
        ("INTERVAL '45 minutes' + TIME '23:30:00'", "00:15:00"),
        ("TIME '00:10:00' - INTERVAL '20 minutes'", "23:50:00"),
        ("TIME '10:00:00' + INTERVAL '3 days 1 hour'", "11:00:00"),
        ("TIME '10:00:00' + INTERVAL '2 months'", "10:00:00"),
    ] {
        assert_eq!(
            value(&format!("CAST({expression} AS TEXT)")),
            text(expected),
            "{expression}"
        );
    }
    assert_eq!(
        value("TIME '10:00:00' - TIME '08:30:00' = INTERVAL '90 minutes'"),
        Value::Bool(true)
    );
    assert!(fails("TIME '10:00:00' + TIME '01:00:00'"));
    assert!(fails("TIME '10:00:00' + 1"));

    // Interval fields are the parts as written; months and time never mix.
    for (field, expected) in [
        ("YEAR", 1),
        ("MONTH", 2),
        ("DAY", 3),
        ("HOUR", 4),
        ("MINUTE", 5),
        ("SECOND", 6),
        ("MICROSECOND", 500_000),
    ] {
        assert_eq!(
            value(&format!(
                "EXTRACT({field} FROM INTERVAL '14 months 3 days 4 hours 5 minutes 6 seconds 500 milliseconds')"
            )),
            Value::Int(expected),
            "{field}"
        );
    }
    assert_eq!(
        value("EXTRACT(HOUR FROM INTERVAL '-25 hours')"),
        Value::Int(-1)
    );
    assert_eq!(
        value("EXTRACT(DAY FROM INTERVAL '-25 hours')"),
        Value::Int(-1)
    );
    // A year is 365.25 days and a further month 30, as in PostgreSQL.
    for (interval, seconds) in [
        ("1 day", 86_400),
        ("14 months 1 second", 31_557_600 + 2 * 2_592_000 + 1),
        ("-1500 milliseconds", -2),
    ] {
        assert_eq!(
            value(&format!("EXTRACT(EPOCH FROM INTERVAL '{interval}')")),
            Value::Int(seconds),
            "{interval}"
        );
    }
    assert!(fails("EXTRACT(WEEK FROM INTERVAL '1 day')"));

    // The first match unless `g`; groups, the whole match and escapes in the replacement.
    for (expression, expected) in [
        ("REGEXP_REPLACE(word, 'fo+', 'X')", "X bar foo"),
        ("REGEXP_REPLACE(word, 'fo+', 'X', 'g')", "X bar X"),
        ("REGEXP_REPLACE(word, 'FO+', 'X', 'gi')", "X bar X"),
        ("REGEXP_REPLACE(word, 'FO+', 'X')", "foo bar foo"),
        (
            "REGEXP_REPLACE(word, '(\\w+) (\\w+)', '\\2 \\1')",
            "bar foo foo",
        ),
        ("REGEXP_REPLACE(word, 'bar', '[\\&]')", "foo [bar] foo"),
        ("REGEXP_REPLACE(word, 'bar', '\\\\$1')", "foo \\$1 foo"),
        (
            "REGEXP_REPLACE(word, 'x*', '-', 'g')",
            "-f-o-o- -b-a-r- -f-o-o-",
        ),
    ] {
        assert_eq!(value(expression), text(expected), "{expression}");
    }
    assert_eq!(value("REGEXP_REPLACE(word, NULL, 'x')"), Value::Null);
    assert!(fails("REGEXP_REPLACE(word, '(', 'x')"));
    assert!(fails("REGEXP_REPLACE(word, 'o', 'x', 'z')"));

    // Rounding a double to digits; names of months and days.
    assert_eq!(value("ROUND(CAST(2.345 AS DOUBLE), 1)"), Value::Float(2.3));
    assert_eq!(
        value("ROUND(CAST(1250 AS DOUBLE), -2)"),
        Value::Float(1300.0)
    );
    // More digits than a double has: nothing finer to round away.
    assert_eq!(value("ROUND(CAST(1.5 AS DOUBLE), 308)"), Value::Float(1.5));
    assert!(fails("ROUND(CAST(1.5 AS DOUBLE), 400)"));
    for (pattern, expected) in [
        ("Dy, DD Mon YYYY", "Mon, 23 Nov 2026"),
        ("DAY|Month|", "MONDAY   |November |"),
        ("day mon", "monday    nov"),
    ] {
        assert_eq!(
            value(&format!("TO_CHAR(DATE '2026-11-23', '{pattern}')")),
            text(expected),
            "{pattern}"
        );
    }
    assert_eq!(
        value("TO_CHAR(TIMESTAMP '1969-12-31T23:00:00Z', 'Dy')"),
        text("Wed")
    );
    assert!(fails("TO_CHAR(TIME '10:00:00', 'Month')"));
}

#[test]
fn like_any_and_fixed_offset_time_zones_follow_their_rules() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE w (id INTEGER PRIMARY KEY, word TEXT, at TIMESTAMP(6), slot TIME(6))",
        &[],
    );
    run(
        &db,
        "INSERT INTO w VALUES (1, 'apple', TIMESTAMP '2026-11-23T20:00:00Z', TIME '01:00:00'), \
         (2, 'berry', NULL, NULL), (3, NULL, NULL, NULL)",
        &[],
    );
    let ids = |predicate: &str| {
        run(
            &db,
            &format!("SELECT id FROM w WHERE {predicate} ORDER BY id"),
            &[],
        )
        .rows
        .into_iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>()
    };
    let int = Value::Int;
    assert_eq!(ids("word LIKE ANY ('a%', '%rry')"), [int(1), int(2)]);
    assert_eq!(ids("word LIKE ANY (ARRAY['a%', 'x%'])"), [int(1)]);
    assert_eq!(ids("word ILIKE ANY ('APP%', 'x')"), [int(1)]);
    // Negated: some pattern does not match.
    assert_eq!(ids("word NOT LIKE ANY ('a%', '%e')"), [int(2)]);
    assert_eq!(ids("word NOT LIKE ANY ('a%', 'b%')"), [int(1), int(2)]);
    // A NULL pattern leaves a non-matching row unknown, a matching row true.
    assert_eq!(ids("word LIKE ANY ('a%', NULL)"), [int(1)]);
    assert_eq!(ids("NOT (word LIKE ANY ('a%', NULL))"), Vec::<Value>::new());
    assert_eq!(ids("word LIKE ANY ('a!%%', 'b%') ESCAPE '!'"), [int(2)]);
    // The operand is bound once, so nesting grows the expression linearly: sixteen
    // levels of eight patterns would otherwise be 8^16 copies of `word`.
    let mut nested = String::from("word");
    for _ in 0..16 {
        nested = format!(
            "CAST(({nested} LIKE ANY ('a%', 'b', 'c', 'd', 'e', 'f', 'g', 'true')) AS TEXT)"
        );
    }
    assert_eq!(ids(&format!("{nested} = 'true'")), [int(1)]);

    // The patterns may be a subquery's rows, the same for every row or per row.
    run(
        &db,
        "CREATE TABLE pat (id INTEGER PRIMARY KEY, p TEXT, owner INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO pat VALUES (1, 'a%', 1), (2, '%rry', 1), (3, 'x%', 2)",
        &[],
    );
    assert_eq!(ids("word LIKE ANY (SELECT p FROM pat)"), [int(1), int(2)]);
    assert_eq!(
        ids("word ILIKE ANY (SELECT UPPER(p) FROM pat WHERE id = 2)"),
        [int(2)]
    );
    assert_eq!(
        ids("word NOT LIKE ANY (SELECT p FROM pat WHERE id < 3)"),
        [int(1), int(2)]
    );
    assert_eq!(
        ids("word LIKE ANY (SELECT p FROM pat WHERE pat.owner = w.id)"),
        [int(1)]
    );
    // Inside a list a subquery is one pattern: a scalar.
    assert_eq!(
        ids("word LIKE ANY ('x', (SELECT p FROM pat WHERE id = 2))"),
        [int(2)]
    );
    assert_eq!(
        ids("word LIKE ANY (ARRAY[(SELECT p FROM pat WHERE id = 1)])"),
        [int(1)]
    );
    // No pattern: neither form holds for any row.
    for form in ["LIKE", "NOT LIKE"] {
        assert_eq!(
            ids(&format!("word {form} ANY (SELECT p FROM pat WHERE id < 0)")),
            Vec::<Value>::new()
        );
    }
    // The pattern bound of a written list holds for a subquery's rows too.
    for id in 4..=66 {
        run(&db, &format!("INSERT INTO pat VALUES ({id}, 'q', 9)"), &[]);
    }
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for (sql, limit) in [
        (
            "SELECT id FROM w WHERE word LIKE ANY (SELECT p FROM pat)",
            true,
        ),
        (
            "SELECT id FROM w WHERE word LIKE ANY (SELECT p, id FROM pat)",
            false,
        ),
        (
            "SELECT id FROM w WHERE word LIKE ANY ('a', (SELECT p FROM pat))",
            false,
        ),
    ] {
        let error = execute(&mut tx, sql, &[]).unwrap_err();
        assert_eq!(
            matches!(error, Error::ResourceLimit(_)),
            limit,
            "{sql}: {error:?}"
        );
    }
    tx.rollback().unwrap();

    let at = |zone: &str| {
        run(
            &db,
            &format!("SELECT CAST(at AT TIME ZONE '{zone}' AS TEXT) AS v FROM w WHERE id = 1"),
            &[],
        )
        .rows[0][0]
            .clone()
    };
    for (zone, expected) in [
        ("UTC", "2026-11-23T20:00:00Z"),
        ("+05:30", "2026-11-24T01:30:00Z"),
        ("+0530", "2026-11-24T01:30:00Z"),
        ("-08", "2026-11-23T12:00:00Z"),
    ] {
        assert_eq!(at(zone), Value::Text(expected.into()), "{zone}");
    }
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for zone in [
        "Asia/Kolkata",
        "+5:30",
        "+05:",
        "+15",
        "+05:60",
        "",
        "05:30",
    ] {
        let sql = format!("SELECT at AT TIME ZONE '{zone}' AS v FROM w WHERE id = 1");
        assert!(execute(&mut tx, &sql, &[]).is_err(), "{zone}");
    }
    for sql in [
        "SELECT id FROM w WHERE word LIKE ANY (SELECT word FROM w)",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, slot TIME(3))",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, slot TIME WITH TIME ZONE)",
        "CREATE TABLE bad (id INTEGER PRIMARY KEY, code CHAR(3))",
    ] {
        assert!(execute(&mut tx, sql, &[]).is_err(), "{sql}");
    }
}

#[test]
fn lateral_derived_tables_run_once_per_row_to_their_left() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE maker (id INTEGER PRIMARY KEY, name TEXT)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE item (id INTEGER PRIMARY KEY, maker INTEGER, price INTEGER)",
        &[],
    );
    run(
        &db,
        "INSERT INTO maker VALUES (1, 'a'), (2, 'b'), (3, 'c')",
        &[],
    );
    run(
        &db,
        "INSERT INTO item VALUES (10, 1, 5), (11, 1, 9), (12, 1, 7), (20, 2, 4)",
        &[],
    );
    let rows = |sql: &str| run(&db, sql, &[]).rows;
    let int = Value::Int;
    let text = |value: &str| Value::Text(value.into());

    // Top two items of each maker: the subquery reads the maker row beside it.
    let top = "SELECT i.id AS id, i.price AS price FROM item i WHERE i.maker = m.id ORDER BY i.price DESC LIMIT 2";
    assert_eq!(
        rows(&format!(
            "SELECT m.name, t.id, t.price FROM maker m, LATERAL ({top}) t ORDER BY m.name, t.price DESC"
        )),
        [
            [text("a"), int(11), int(9)],
            [text("a"), int(12), int(7)],
            [text("b"), int(20), int(4)],
        ]
    );
    assert_eq!(
        rows(&format!(
            "SELECT m.name, t.id FROM maker m CROSS JOIN LATERAL ({top}) t WHERE t.price > 6 ORDER BY t.id"
        )),
        [[text("a"), int(11)], [text("a"), int(12)]]
    );
    // LEFT JOIN keeps a row whose subquery returns nothing, or nothing that passes ON.
    assert_eq!(
        rows(&format!(
            "SELECT m.name, t.price FROM maker m LEFT JOIN LATERAL ({top}) t ON t.price > 4 \
             ORDER BY m.name, t.price"
        )),
        [
            [text("a"), int(7)],
            [text("a"), int(9)],
            [text("b"), Value::Null],
            [text("c"), Value::Null],
        ]
    );
    // An aggregate per row, a parameter inside, and a second lateral reading the first.
    assert_eq!(
        run(
            &db,
            "SELECT m.id, s.total, d.twice FROM maker m, \
             LATERAL (SELECT COALESCE(SUM(i.price), 0) + ? AS total FROM item i WHERE i.maker = m.id) s, \
             LATERAL (SELECT s.total * 2 AS twice FROM maker one WHERE one.id = m.id) d ORDER BY m.id",
            &[int(100)],
        )
        .rows,
        [
            [int(1), int(121), int(242)],
            [int(2), int(104), int(208)],
            [int(3), int(100), int(200)],
        ]
    );
    // It agrees with the correlated scalar subquery it generalizes.
    assert_eq!(
        rows(
            "SELECT m.id, c.n FROM maker m, LATERAL (SELECT COUNT(*) AS n FROM item i WHERE i.maker = m.id) c ORDER BY m.id"
        ),
        rows(
            "SELECT m.id, (SELECT COUNT(*) FROM item i WHERE i.maker = m.id) AS n FROM maker m ORDER BY m.id"
        )
    );
    // USING and NATURAL onto LATERAL and UNNEST: the equality, and one merged column.
    let priced = "SELECT i.maker AS id, i.price AS price FROM item i WHERE i.price > 6";
    assert_eq!(
        rows(&format!(
            "SELECT id, name, t.price FROM maker m JOIN LATERAL ({priced}) t USING (id) ORDER BY t.price"
        )),
        [[int(1), text("a"), int(7)], [int(1), text("a"), int(9)]]
    );
    assert_eq!(
        rows(&format!(
            "SELECT id, t.price FROM maker m LEFT JOIN LATERAL ({priced} AND i.maker <= m.id) t USING (id) \
             ORDER BY id, t.price"
        )),
        [
            [int(1), int(7)],
            [int(1), int(9)],
            [int(2), Value::Null],
            [int(3), Value::Null],
        ]
    );
    let array = |items: &[i64]| [Value::Array(items.iter().map(|item| int(*item)).collect())];
    assert_eq!(
        run(
            &db,
            "SELECT id, name FROM maker m NATURAL JOIN UNNEST($1) AS u(id) ORDER BY id",
            &array(&[3, 2, 9, 2])
        )
        .rows,
        [
            [int(2), text("b")],
            [int(2), text("b")],
            [int(3), text("c")]
        ]
    );
    assert_eq!(
        run(
            &db,
            "SELECT * FROM maker m LEFT JOIN UNNEST($1) AS u(id) USING (id) ORDER BY id",
            &array(&[3, 3])
        )
        .rows,
        [
            [int(1), text("a")],
            [int(2), text("b")],
            [int(3), text("c")],
            [int(3), text("c")]
        ]
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for sql in [
        // A USING name the lateral subquery does not return.
        "SELECT m.id FROM maker m JOIN LATERAL (SELECT i.price AS price FROM item i) t USING (id)",
        // The kept side cannot depend on the other side.
        "SELECT m.id FROM maker m RIGHT JOIN LATERAL (SELECT i.id AS id FROM item i WHERE i.maker = m.id) t ON TRUE",
        "SELECT m.id FROM maker m FULL JOIN LATERAL (SELECT i.id AS id FROM item i WHERE i.maker = m.id) t ON TRUE",
        // Unknown names are reported whatever the row count.
        "SELECT m.id FROM maker m, LATERAL (SELECT i.id AS id FROM item i WHERE i.maker = m.nope) t WHERE m.id = 99",
        // A source to the right is not visible.
        "SELECT m.id FROM LATERAL (SELECT i.id AS id FROM item i WHERE i.maker = m.id) t, maker m",
        "SELECT m.id FROM maker m, LATERAL (SELECT i.id AS id FROM item i WHERE i.maker = m.id)",
    ] {
        assert!(execute(&mut tx, sql, &[]).is_err(), "{sql}");
    }
}

/// Lookup plans must return exactly what the scan returns, in the scan's order, and must
/// leave every error the scan would raise in place.
#[test]
fn lookup_plans_for_in_lists_joins_and_limits_match_the_scan() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE plan_owners (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE plan_items (id INTEGER PRIMARY KEY, owner INTEGER, grp INTEGER NOT NULL, tag TEXT)",
        &[],
    );
    run(&db, "CREATE INDEX plan_items_grp ON plan_items (grp)", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for id in 0..20 {
        execute(
            &mut tx,
            "INSERT INTO plan_owners VALUES ($1,$2)",
            &[Value::Int(id), Value::Text(format!("owner-{id}"))],
        )
        .unwrap();
    }
    for id in 0..600 {
        execute(
            &mut tx,
            "INSERT INTO plan_items VALUES ($1,$2,$3,$4)",
            &[
                Value::Int(id),
                // Owners 20..24 do not exist; every seventh item has none.
                if id % 7 == 0 {
                    Value::Null
                } else {
                    Value::Int(id % 25)
                },
                Value::Int(id % 40),
                if id % 3 == 0 {
                    Value::Null
                } else {
                    Value::Text(format!("tag-{}", id % 5))
                },
            ],
        )
        .unwrap();
    }
    tx.commit("plan-rows").unwrap();

    // `+ 0` keeps the comparison off the lookup path: the scan is the reference.
    for (lookup, scan, expected_plan) in [
        (
            "SELECT id, tag FROM plan_items WHERE id IN (5, 3, 3, 599, 9999, 0)",
            "SELECT id, tag FROM plan_items WHERE id + 0 IN (5, 3, 3, 599, 9999, 0)",
            "Primary-key lookups plan_items (5 keys",
        ),
        (
            "SELECT id, grp FROM plan_items WHERE grp IN (39, 1, 1, 77) AND tag IS NOT NULL",
            "SELECT id, grp FROM plan_items WHERE grp + 0 IN (39, 1, 1, 77) AND tag IS NOT NULL",
            "Ordered-index lookups plan_items_grp on plan_items (3 keys",
        ),
        (
            "SELECT i.id, o.name FROM plan_items i JOIN plan_owners o ON i.owner = o.id WHERE i.id = 17",
            "SELECT i.id, o.name FROM plan_items i JOIN plan_owners o ON i.owner = o.id WHERE i.id + 0 = 17",
            "Primary-key lookup plan_items",
        ),
        (
            "SELECT i.id, o.name FROM plan_items i LEFT JOIN plan_owners o ON i.owner = o.id WHERE i.grp = 21 AND o.name IS NULL",
            "SELECT i.id, o.name FROM plan_items i LEFT JOIN plan_owners o ON i.owner = o.id WHERE i.grp + 0 = 21 AND o.name IS NULL",
            "Ordered-index lookup plan_items_grp",
        ),
        (
            "SELECT i.id, o.name FROM plan_items i JOIN plan_owners o ON i.owner = o.id WHERE i.id IN (1, 2, 3, 4) AND o.name = 'owner-3'",
            "SELECT i.id, o.name FROM plan_items i JOIN plan_owners o ON i.owner = o.id WHERE i.id + 0 IN (1, 2, 3, 4) AND o.name = 'owner-3'",
            "Primary-key lookups plan_items (4 keys",
        ),
    ] {
        let expected = run(&db, scan, &[]).rows;
        assert!(!expected.is_empty(), "{scan}");
        assert_eq!(run(&db, lookup, &[]).rows, expected, "{lookup}");
        assert!(plan(&db, lookup, &[]).contains(expected_plan), "{lookup}");
        assert!(plan(&db, scan, &[]).contains("Scan plan_items"), "{scan}");
    }

    // A conjunct that can fail, or a join that is not a plain typed equality, keeps the scan.
    for sql in [
        "SELECT i.id FROM plan_items i JOIN plan_owners o ON i.owner = o.id WHERE i.id = 17 AND 1 / (i.grp - i.grp) = 1",
        "SELECT id FROM plan_items WHERE id IN (1, 2) AND 1 / (grp - grp) = 1",
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        assert!(execute(&mut tx, sql, &[]).is_err(), "{sql}");
    }
    assert!(
        plan(
            &db,
            "SELECT i.id FROM plan_items i JOIN plan_owners o ON i.owner + 0 = o.id WHERE i.id = 17",
            &[]
        )
        .contains("Scan plan_items")
    );

    // LIMIT stops the read early without changing which rows come back.
    let ids = |sql: &str| {
        run(&db, sql, &[])
            .rows
            .into_iter()
            .map(|row| row[0].clone())
            .collect::<Vec<_>>()
    };
    let range = |ids: std::ops::Range<i64>| ids.map(Value::Int).collect::<Vec<_>>();
    assert_eq!(
        ids("SELECT id FROM plan_items LIMIT 5 OFFSET 2"),
        range(2..7)
    );
    assert_eq!(
        ids("SELECT id FROM plan_items ORDER BY id LIMIT 3"),
        range(0..3)
    );
    assert_eq!(
        ids("SELECT id FROM plan_items ORDER BY id DESC LIMIT 2"),
        [Value::Int(599), Value::Int(598)]
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    tx.charge(10_000_000 - 200).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "SELECT id FROM plan_items ORDER BY id LIMIT 3",
            &[]
        )
        .unwrap()
        .rows
        .len(),
        3,
        "a three-row LIMIT fits a budget far below one unit per stored row"
    );

    // An equality join with more distinct outer keys than the fixed cap still uses lookups
    // when the inner table is much larger than the key set.
    run(
        &db,
        "CREATE TABLE plan_wide (id INTEGER PRIMARY KEY, item INTEGER NOT NULL)",
        &[],
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for id in 0..300 {
        execute(
            &mut tx,
            "INSERT INTO plan_wide VALUES ($1,$2)",
            &[Value::Int(id), Value::Int(id * 2)],
        )
        .unwrap();
    }
    tx.commit("plan-wide").unwrap();
    for id in 600..1400 {
        run(
            &db,
            "INSERT INTO plan_items VALUES ($1,NULL,0,NULL)",
            &[Value::Int(id)],
        );
    }
    assert_eq!(
        run(
            &db,
            "SELECT COUNT(*) FROM plan_wide w JOIN plan_items i ON w.item = i.id",
            &[]
        )
        .rows,
        [[Value::Int(300)]]
    );

    // Writes choose their rows the same way.
    assert_eq!(
        run(
            &db,
            "UPDATE plan_items SET tag = 'hit' WHERE id IN (2, 4, 4, 100000)",
            &[]
        )
        .affected,
        2
    );
    assert_eq!(
        run(&db, "DELETE FROM plan_items WHERE grp IN (38, 39)", &[]).affected,
        30
    );
    assert_eq!(
        ids("SELECT id FROM plan_items WHERE tag = 'hit'"),
        [Value::Int(2), Value::Int(4)]
    );
    db.check_integrity().unwrap();
}

/// A cached parse holds syntax only: names, types and parameters are resolved again on
/// every execution, so the same text follows schema changes and still checks its arguments.
#[test]
fn a_repeated_statement_text_follows_schema_changes_and_rechecks_parameters() {
    let (_directory, db) = database();
    let text = "SELECT * FROM cached_shape WHERE id = $1";
    run(
        &db,
        "CREATE TABLE cached_shape (id INTEGER PRIMARY KEY, a TEXT NOT NULL)",
        &[],
    );
    run(&db, "INSERT INTO cached_shape VALUES (1, 'first')", &[]);
    for _ in 0..3 {
        let result = run(&db, text, &[Value::Int(1)]);
        assert_eq!(result.columns, ["id", "a"]);
        assert_eq!(result.rows, [[Value::Int(1), Value::Text("first".into())]]);
    }
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(&mut tx, text, &[]),
        Err(Error::Validation(_))
    ));
    run(&db, "DROP TABLE cached_shape", &[]);
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, text, &[Value::Int(1)]).is_err());
    run(
        &db,
        "CREATE TABLE cached_shape (id INTEGER PRIMARY KEY, b INTEGER NOT NULL, c INTEGER NOT NULL)",
        &[],
    );
    run(&db, "INSERT INTO cached_shape VALUES (1, 2, 3)", &[]);
    let result = run(&db, text, &[Value::Int(1)]);
    assert_eq!(result.columns, ["id", "b", "c"]);
    assert_eq!(result.rows, [[Value::Int(1), Value::Int(2), Value::Int(3)]]);
    // A session without a grant gets no help from another session's cached parse.
    let stranger = db.session("stranger", "catalog");
    let mut tx = db.begin(&stranger).unwrap();
    assert!(matches!(
        execute(&mut tx, text, &[Value::Int(1)]),
        Err(Error::Denied)
    ));
}

#[test]
fn fractional_second_precision_rounds_on_every_assignment_and_cast() {
    let (directory, db) = database();
    run(
        &db,
        "CREATE TABLE tick (at TIMESTAMP(0) PRIMARY KEY, seen TIMESTAMP(3), slot TIME(1))",
        &[],
    );
    run(
        &db,
        "INSERT INTO tick VALUES (TIMESTAMP '2026-11-23T10:00:00.4Z', \
         TIMESTAMP '2026-11-23T10:00:00.123456Z', TIME '10:15:30.25')",
        &[],
    );
    let texts = |db: &Database, sql: &str| {
        run(db, sql, &[])
            .rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| match value {
                        Value::Text(text) => text,
                        other => panic!("expected text, got {other:?}"),
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let all = "SELECT CAST(at AS TEXT) AS a, CAST(seen AS TEXT) AS b, CAST(slot AS TEXT) AS c \
               FROM tick ORDER BY at";
    assert_eq!(
        texts(&db, all),
        [[
            "2026-11-23T10:00:00Z",
            "2026-11-23T10:00:00.123000Z",
            "10:15:30.300000"
        ]]
    );
    // The key is the rounded value: the same second again is the same row.
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert_eq!(
        execute(
            &mut tx,
            "INSERT INTO tick VALUES (TIMESTAMP '2026-11-23T09:59:59.5Z', NULL, NULL)",
            &[]
        )
        .unwrap_err(),
        Error::Constraint
    );
    // No 24:00:00 and no wrap to midnight.
    assert!(
        execute(
            &mut tx,
            "INSERT INTO tick VALUES (TIMESTAMP '2026-11-23T11:00:00Z', NULL, TIME '23:59:59.96')",
            &[]
        )
        .is_err()
    );
    tx.rollback().unwrap();
    // UPDATE, INSERT ... SELECT and the clock round the same way.
    run(
        &db,
        "UPDATE tick SET seen = TIMESTAMP '2026-11-23T10:00:00.9995Z', slot = TIME '00:00:00.04'",
        &[],
    );
    run(
        &db,
        "INSERT INTO tick SELECT at + INTERVAL '1500 milliseconds', NOW(), slot FROM tick",
        &[],
    );
    assert_eq!(
        ints(run(
            &db,
            "SELECT COUNT(*) FROM tick WHERE seen = CAST(seen AS TIMESTAMP(3)) \
             AND at = CAST(at AS TIMESTAMP(0))",
            &[]
        )),
        [[2]]
    );
    // What was stored survives a reopen with its precision.
    drop(db);
    let db = Database::open(directory.path(), [17; 32]).unwrap();
    assert_eq!(
        texts(
            &db,
            "SELECT CAST(at AS TEXT) AS a, CAST(seen AS TEXT) AS b, CAST(slot AS TEXT) AS c \
             FROM tick WHERE at < TIMESTAMP '2026-11-23T10:00:01Z'"
        ),
        [["2026-11-23T10:00:00Z", "2026-11-23T10:00:01Z", "00:00:00"]]
    );
    run(
        &db,
        "INSERT INTO tick VALUES (TIMESTAMP '2026-11-23T12:00:00.5Z', NULL, NULL)",
        &[],
    );
    assert_eq!(
        texts(
            &db,
            "SELECT CAST(MAX(at) AS TEXT) AS a, CAST(CAST(TIMESTAMP '2026-11-23T10:00:00.0005Z' AS TIMESTAMP(3)) AS TEXT) AS b, \
             CAST(CAST('10:15:30.96' AS TIME(1)) AS TEXT) AS c FROM tick"
        ),
        [[
            "2026-11-23T12:00:01Z",
            "2026-11-23T10:00:00.001000Z",
            "10:15:31"
        ]]
    );

    // A change of precision alone needs no conversion and rounds what is stored.
    run(
        &db,
        "ALTER TABLE tick ALTER COLUMN seen SET DATA TYPE TIMESTAMP(0)",
        &[],
    );
    assert_eq!(
        ints(run(
            &db,
            "SELECT COUNT(*), COUNT(seen) FROM tick WHERE seen IS NULL OR seen = CAST(seen AS TIMESTAMP(0))",
            &[]
        )),
        [[3, 2]]
    );
    run(&db, "CREATE TABLE raw (at TIMESTAMP PRIMARY KEY)", &[]);
    run(
        &db,
        "INSERT INTO raw VALUES (TIMESTAMP '2026-11-23T10:00:00.2Z'), (TIMESTAMP '2026-11-23T10:00:00.4Z')",
        &[],
    );
    // Two rows that would round onto one key fail the change and stay as they were.
    let alter = |db: &Database, sql: &str| {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        execute(&mut tx, sql, &[]).and_then(|_| tx.commit(sql).map(|_| ()))
    };
    assert_eq!(
        alter(
            &db,
            "ALTER TABLE raw ALTER COLUMN at SET DATA TYPE TIMESTAMP(0)"
        )
        .unwrap_err(),
        Error::Constraint
    );
    // Another base type still needs a conversion.
    assert!(matches!(
        alter(&db, "ALTER TABLE raw ALTER COLUMN at SET DATA TYPE TIME(0)").unwrap_err(),
        Error::Validation(_)
    ));
    let raw = "SELECT CAST(at AS TEXT) AS a FROM raw ORDER BY at";
    assert_eq!(
        texts(&db, raw),
        [
            ["2026-11-23T10:00:00.200000Z"],
            ["2026-11-23T10:00:00.400000Z"]
        ]
    );
    run(
        &db,
        "DELETE FROM raw WHERE at = TIMESTAMP '2026-11-23T10:00:00.4Z'",
        &[],
    );
    alter(
        &db,
        "ALTER TABLE raw ALTER COLUMN at SET DATA TYPE TIMESTAMP(0)",
    )
    .unwrap();
    assert_eq!(texts(&db, raw), [["2026-11-23T10:00:00Z"]]);
    // Back to full precision: stored values are kept, later ones are no longer rounded.
    alter(
        &db,
        "ALTER TABLE raw ALTER COLUMN at SET DATA TYPE TIMESTAMP",
    )
    .unwrap();
    run(
        &db,
        "INSERT INTO raw VALUES (TIMESTAMP '2026-11-23T10:00:00.5Z')",
        &[],
    );
    assert_eq!(
        texts(&db, raw),
        [["2026-11-23T10:00:00Z"], ["2026-11-23T10:00:00.500000Z"]]
    );
    // The value an added column backfills is rounded like any assignment.
    alter(
        &db,
        "ALTER TABLE raw ADD COLUMN seen TIMESTAMP(0) NOT NULL DEFAULT TIMESTAMP '2026-11-23T10:00:00.6Z'",
    )
    .unwrap();
    assert_eq!(
        texts(&db, "SELECT DISTINCT CAST(seen AS TEXT) AS s FROM raw"),
        [["2026-11-23T10:00:01Z"]]
    );
}

/// A lookup whose key states the whole predicate skips the recheck. The rows, their labels
/// must be what the recheck would have left.
#[test]
fn a_lookup_that_states_the_whole_predicate_keeps_rows_and_volatile_labels() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE covered_kv (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, v TEXT) WITH (STORAGE = MEMORY_ONLY)",
        &[],
    );
    run(&db, "CREATE INDEX covered_kv_grp ON covered_kv (grp)", &[]);
    for id in 0..40 {
        run(
            &db,
            "INSERT INTO covered_kv VALUES ($1,$2,$3)",
            &[
                Value::Int(id),
                Value::Int(id % 4),
                Value::Text(format!("v{id}")),
            ],
        );
    }
    for (covered, reference, rows) in [
        (
            "SELECT id, v FROM covered_kv WHERE id = 7",
            "SELECT id, v FROM covered_kv WHERE id + 0 = 7",
            1,
        ),
        (
            "SELECT id, v FROM covered_kv WHERE id IN (3, 9, 9, 500)",
            "SELECT id, v FROM covered_kv WHERE id + 0 IN (3, 9, 9, 500)",
            2,
        ),
        (
            "SELECT id, v FROM covered_kv WHERE grp = 2",
            "SELECT id, v FROM covered_kv WHERE grp + 0 = 2",
            10,
        ),
        (
            "SELECT id, v FROM covered_kv WHERE grp IN (1, 3)",
            "SELECT id, v FROM covered_kv WHERE grp + 0 IN (1, 3)",
            20,
        ),
        // Not the whole predicate: a second condition on the key, or one beside it.
        (
            "SELECT id, v FROM covered_kv WHERE id = 7 AND id = 8",
            "SELECT id, v FROM covered_kv WHERE id + 0 = 7 AND id + 0 = 8",
            0,
        ),
        (
            "SELECT id, v FROM covered_kv WHERE id IN (3, 9) AND id IN (9, 11)",
            "SELECT id, v FROM covered_kv WHERE id + 0 IN (3, 9) AND id + 0 IN (9, 11)",
            1,
        ),
        (
            "SELECT id, v FROM covered_kv WHERE grp = 2 AND v <> 'v6'",
            "SELECT id, v FROM covered_kv WHERE grp + 0 = 2 AND v <> 'v6'",
            9,
        ),
    ] {
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let expected = execute_labeled(&mut tx, reference, &[]).unwrap();
        let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
        let actual = execute_labeled(&mut tx, covered, &[]).unwrap();
        assert_eq!(actual.relation.rows.len(), rows, "{covered}");
        assert_eq!(actual.relation.rows, expected.relation.rows, "{covered}");
        assert_eq!(
            actual.relation.provenance,
            Provenance::Volatile,
            "{covered}"
        );
    }
}

/// Lookups return only the columns a query names. A row policy still sees the whole row,
/// and a column the session may not read is still refused, not silently left out.
#[test]
fn pruned_lookups_still_apply_row_policies_and_field_denials() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE pruned (id INTEGER PRIMARY KEY, grp INTEGER NOT NULL, owner TEXT NOT NULL, secret TEXT NOT NULL)",
        &[],
    );
    run(&db, "CREATE INDEX pruned_grp ON pruned (grp)", &[]);
    for id in 0..12 {
        run(
            &db,
            "INSERT INTO pruned VALUES ($1,$2,$3,'s')",
            &[
                Value::Int(id),
                Value::Int(id % 3),
                Value::Text(if id % 2 == 0 { "ann" } else { "bob" }.into()),
            ],
        );
    }
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "ann",
            "catalog",
            "pruned",
            AccessPolicy {
                read: true,
                // The policy reads a column none of the queries below select.
                using: Some(db_core::Expr::eq(
                    db_core::Expr::column("owner"),
                    db_core::Expr::Literal(Value::Text("ann".into())),
                )),
                denied_fields: ["secret".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("pruned-grant").unwrap();
    let ann = db.session("ann", "catalog");
    let query = |sql: &str| {
        let mut tx = db.begin(&ann).unwrap();
        execute(&mut tx, sql, &[]).map(|result| result.rows)
    };
    let ints = |values: &[i64]| -> Vec<Vec<Value>> {
        values
            .iter()
            .map(|value| vec![Value::Int(*value)])
            .collect()
    };
    assert_eq!(
        query("SELECT id FROM pruned WHERE id = 4").unwrap(),
        ints(&[4])
    );
    assert!(
        query("SELECT id FROM pruned WHERE id = 5")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        query("SELECT id FROM pruned WHERE id IN (1, 2, 3, 6)").unwrap(),
        ints(&[2, 6])
    );
    assert_eq!(
        query("SELECT id FROM pruned WHERE grp = 0").unwrap(),
        ints(&[0, 6])
    );
    assert_eq!(
        query("SELECT grp FROM pruned WHERE id = 4").unwrap(),
        ints(&[1])
    );
    for sql in [
        "SELECT secret FROM pruned WHERE id = 4",
        "SELECT id FROM pruned WHERE id = 4 AND secret = 's'",
        "SELECT * FROM pruned WHERE id IN (2, 4)",
    ] {
        assert!(query(sql).is_err(), "{sql}");
    }
    // The administrator's `SELECT *` through the same lookups returns every column.
    assert_eq!(
        run(&db, "SELECT * FROM pruned WHERE id = 5", &[]).rows,
        [[
            Value::Int(5),
            Value::Int(2),
            Value::Text("bob".into()),
            Value::Text("s".into())
        ]]
    );
}

/// `ORDER BY ... LIMIT` may keep only the rows that can still be returned. Whatever it
/// keeps, the result must be the same prefix of the full stable sort.
#[test]
fn limited_ordering_returns_the_same_rows_as_the_full_sort() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE ranked (id INTEGER PRIMARY KEY, score INTEGER, label TEXT, flag BOOLEAN NOT NULL, weight DECIMAL(10,2) NOT NULL)",
        &[],
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for id in 0..700i64 {
        execute(
            &mut tx,
            "INSERT INTO ranked VALUES ($1,$2,$3,$4,$5)",
            &[
                Value::Int(id),
                // Many ties and some NULLs, so tie order and NULL placement both matter.
                if id % 13 == 0 {
                    Value::Null
                } else {
                    Value::Int((id * 7919) % 23)
                },
                if id % 17 == 0 {
                    Value::Null
                } else {
                    Value::Text(format!("l{}", (id * 31) % 11))
                },
                Value::Bool(id % 3 == 0),
                Value::Decimal {
                    coefficient: i128::from((id * 37) % 500),
                    scale: 2,
                },
            ],
        )
        .unwrap();
    }
    tx.commit("ranked-rows").unwrap();
    let rows = |sql: &str| run(&db, sql, &[]).rows;
    for ordering in [
        "score DESC, id",
        "score, id DESC",
        "score",
        "label, score DESC",
        "label DESC NULLS LAST, flag, id",
        "flag DESC, label NULLS FIRST",
        "score DESC NULLS LAST",
        // Not plain Int, Text or Bool keys: these take the general path.
        "weight DESC, id",
        "score + 0 DESC, id",
        "id",
    ] {
        let full = rows(&format!(
            "SELECT id, score, label FROM ranked ORDER BY {ordering}"
        ));
        assert_eq!(full.len(), 700);
        for (limit, offset) in [
            (1, 0),
            (20, 0),
            (20, 5),
            (64, 0),
            (200, 150),
            (699, 0),
            (5000, 0),
            (0, 3),
        ] {
            let expected: Vec<_> = full.iter().skip(offset).take(limit).cloned().collect();
            let limited = rows(&format!(
                "SELECT id, score, label FROM ranked ORDER BY {ordering} LIMIT {limit} OFFSET {offset}"
            ));
            assert_eq!(
                limited, expected,
                "ORDER BY {ordering} LIMIT {limit} OFFSET {offset}"
            );
        }
        // A key that is not projected, and a filter that leaves the general path in charge.
        let ids: Vec<_> = full.iter().map(|row| vec![row[0].clone()]).collect();
        assert_eq!(
            rows(&format!(
                "SELECT id FROM ranked ORDER BY {ordering} LIMIT 30"
            )),
            ids[..30],
            "{ordering}"
        );
        let filtered = rows(&format!(
            "SELECT id, score, label FROM ranked WHERE flag ORDER BY {ordering}"
        ));
        assert_eq!(
            rows(&format!(
                "SELECT id, score, label FROM ranked WHERE flag ORDER BY {ordering} LIMIT 25"
            )),
            filtered[..25],
            "filtered {ordering}"
        );
    }

    // A session that sees only some rows, with a field it may not read.
    let mut admin = db.begin(&db.admin_session("catalog")).unwrap();
    admin
        .grant(
            "viewer",
            "catalog",
            "ranked",
            AccessPolicy {
                read: true,
                using: Some(db_core::Expr::eq(
                    db_core::Expr::column("flag"),
                    db_core::Expr::Literal(Value::Bool(true)),
                )),
                denied_fields: ["weight".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("ranked-grant").unwrap();
    let viewer = db.session("viewer", "catalog");
    let as_viewer = |sql: &str| {
        let mut tx = db.begin(&viewer).unwrap();
        execute(&mut tx, sql, &[]).map(|result| result.rows)
    };
    let visible = as_viewer("SELECT id, score FROM ranked ORDER BY score DESC, id").unwrap();
    assert_eq!(visible.len(), 234);
    assert_eq!(
        as_viewer("SELECT id, score FROM ranked ORDER BY score DESC, id LIMIT 40").unwrap(),
        visible[..40]
    );
    assert!(as_viewer("SELECT id FROM ranked ORDER BY weight LIMIT 5").is_err());
    assert!(as_viewer("SELECT id, weight FROM ranked ORDER BY score LIMIT 5").is_err());
}

#[test]
fn limited_ordering_holds_its_rows_within_the_byte_budget() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE wide (id INTEGER PRIMARY KEY, pad TEXT NOT NULL)",
        &[],
    );
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    for id in 0..200i64 {
        execute(
            &mut tx,
            "INSERT INTO wide VALUES ($1, $2)",
            &[Value::Int(id), Value::Text("x".repeat(8 * 1024))],
        )
        .unwrap();
    }
    tx.commit("wide-rows").unwrap();
    let narrow = db.clone().with_limits(db_core::Limits {
        transaction_bytes: 128 * 1024,
        ..db_core::Limits::default()
    });
    let query = |limit: usize| {
        let mut tx = narrow.begin(&narrow.admin_session("catalog")).unwrap();
        let result = execute(
            &mut tx,
            &format!("SELECT id, pad FROM wide ORDER BY id DESC LIMIT {limit}"),
            &[],
        );
        tx.rollback().unwrap();
        result
    };
    // Two 8 KiB rows fit: candidates beyond them are pruned before the budget is passed,
    // even though the scan would otherwise collect 64 before its first pruning.
    let ids: Vec<i64> = query(2)
        .unwrap()
        .rows
        .into_iter()
        .map(|row| match &row[0] {
            Value::Int(id) => *id,
            other => panic!("expected integer, got {other:?}"),
        })
        .collect();
    assert_eq!(ids, [199, 198]);
    // Thirty of them do not, and the scan itself refuses to hold them: before this was
    // charged, the candidates were only noticed once the finished result was.
    assert!(matches!(
        query(30),
        Err(Error::ResourceLimit(message)) if message == "SQL ordered limit memory"
    ));
}

#[test]
fn constant_filters_run_before_joins_and_agree_with_filtering_after() {
    let (_directory, db) = database();
    run(
        &db,
        "CREATE TABLE owners (id INTEGER PRIMARY KEY, region TEXT NOT NULL, grade INTEGER)",
        &[],
    );
    // A composite key: no single-column index, so joining on `owner_id` is never a probe.
    run(
        &db,
        "CREATE TABLE items (owner_id INTEGER, n INTEGER, tag TEXT, PRIMARY KEY (owner_id, n))",
        &[],
    );
    run(
        &db,
        "CREATE TABLE notes (id INTEGER PRIMARY KEY, owner_id INTEGER, body TEXT NOT NULL)",
        &[],
    );
    let values = |rows: Vec<String>| rows.join(", ");
    let owners = (0..30)
        .map(|i| {
            let grade = if i % 5 == 0 {
                "NULL".to_string()
            } else {
                (i % 4).to_string()
            };
            format!("({i}, 'r{}', {grade})", i % 3)
        })
        .collect();
    // Owners 25..30 have no items; owner 100 does not exist.
    let items = (0..25)
        .chain([100])
        .flat_map(|owner| {
            (0..owner % 4 + 1).map(move |n| {
                let tag = if (owner + n) % 3 == 0 {
                    "NULL".to_string()
                } else {
                    format!("'t{n}'")
                };
                format!("({owner}, {n}, {tag})")
            })
        })
        .collect();
    let notes = (0..20)
        .map(|i| {
            let owner = if i % 7 == 0 {
                "NULL".to_string()
            } else {
                (i % 10).to_string()
            };
            format!("({i}, {owner}, 'b{}')", i % 4)
        })
        .collect();
    for (table, rows) in [("owners", owners), ("items", items), ("notes", notes)] {
        run(
            &db,
            &format!("INSERT INTO {table} VALUES {}", values(rows)),
            &[],
        );
    }

    const TWO: &str =
        "SELECT o.id AS owner, i.n AS n FROM owners o JOIN items i ON i.owner_id = o.id";
    const LEFT: &str =
        "SELECT o.id AS owner, i.n AS n FROM owners o LEFT JOIN items i ON i.owner_id = o.id";
    const THREE: &str = "SELECT o.id AS owner, i.n AS n, t.id AS note FROM owners o JOIN items i ON i.owner_id = o.id JOIN notes t ON t.owner_id = o.id";
    for (from, predicate, pushed) in [
        (TWO, "o.region = 'r1'", "o"),
        (TWO, "i.tag = 't1'", "i"),
        (
            TWO,
            "o.grade IS NULL AND i.n > 0 AND i.tag IS NOT NULL",
            "oi",
        ),
        (TWO, "3 >= o.grade AND (i.n = 0 OR i.n = 2)", "oi"),
        (THREE, "t.body = 'b3' AND (i.n = 0 OR i.n = 2)", "it"),
        (THREE, "o.id < 9 AND t.id <> 4", "ot"),
        // The padded side of an outer join: filtering it first would turn dropped rows
        // into padded ones that `IS NULL` accepts.
        (LEFT, "i.tag IS NULL", ""),
        (LEFT, "o.region = 'r2' AND i.n = 1", "o"),
        // One conjunct that is not a comparison with a constant keeps every filter above.
        (TWO, "i.tag = 't1' AND o.grade + 1 > 1", ""),
        (TWO, "i.tag = 't1' AND i.n = o.grade", ""),
        // A constant of another type could raise, and a RIGHT join keeps unmatched rows.
        (TWO, "i.n = 1.5", ""),
        (
            "SELECT o.id AS owner, i.n AS n FROM owners o RIGHT JOIN items i ON i.owner_id = o.id",
            "i.n = 1",
            "",
        ),
    ] {
        let query = format!("{from} WHERE {predicate}");
        // `1 = 1` is no column comparison, so the reference filters only after its joins.
        let reference = format!("{query} AND 1 = 1");
        let chosen = plan(&db, &query, &[]);
        for alias in ["o", "i", "t"] {
            assert_eq!(
                chosen.contains(&format!("Filter {alias} before its join")),
                pushed.contains(alias),
                "{query}: {chosen}"
            );
        }
        assert!(
            !plan(&db, &reference, &[]).contains("before its join"),
            "{query}"
        );
        let rows = run(&db, &query, &[]).rows;
        assert_eq!(rows, run(&db, &reference, &[]).rows, "{query}");
        if !pushed.is_empty() {
            assert!(!rows.is_empty(), "{query} tests nothing");
        }
    }

    // Filtering `i` first would leave no joined row to divide on and hide the error.
    let failing = format!("{TWO} WHERE i.n = 99 AND 1 / (o.id - o.id) = 1");
    let mut tx = db.begin(&db.admin_session("catalog")).unwrap();
    assert!(execute(&mut tx, &failing, &[]).is_err());
    drop(tx);

    // 100 x 100 rows share one join key; one right row passes the filter.
    run(
        &db,
        "CREATE TABLE lefts (id INTEGER PRIMARY KEY, k INTEGER NOT NULL)",
        &[],
    );
    run(
        &db,
        "CREATE TABLE rights (id INTEGER PRIMARY KEY, k INTEGER NOT NULL, tag TEXT NOT NULL)",
        &[],
    );
    let lefts = (0..100).map(|i| format!("({i}, 0)")).collect();
    let rights = (0..100)
        .map(|i| format!("({i}, 0, '{}')", if i == 7 { "x" } else { "y" }))
        .collect();
    for (table, rows) in [("lefts", lefts), ("rights", rights)] {
        run(
            &db,
            &format!("INSERT INTO {table} VALUES {}", values(rows)),
            &[],
        );
    }
    let bounded = db.clone().with_limits(db_core::Limits {
        rows: 1000,
        ..db_core::Limits::default()
    });
    let query =
        "SELECT l.id AS l, r.id AS r FROM lefts l JOIN rights r ON r.k = l.k WHERE r.tag = 'x'";
    assert_eq!(run(&bounded, query, &[]).rows.len(), 100);
    let mut tx = bounded.begin(&bounded.admin_session("catalog")).unwrap();
    assert!(matches!(
        execute(&mut tx, &format!("{query} AND 1 = 1"), &[]),
        Err(Error::ResourceLimit(_))
    ));
}
