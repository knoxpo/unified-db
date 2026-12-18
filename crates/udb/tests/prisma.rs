//! `udb import prisma` against the database Prisma's own migration made: the converted schema
//! creates and drops no table or column there, and pushing it leaves every column type, index
//! and constraint as Prisma made it. Runs against the PostgreSQL 17+ server `UDB_PG_URL`
//! names, in a database of its own; skipped when the variable is unset.
use postgres::{Client, Config, NoTls};
use std::collections::BTreeSet;
use udb::{desired, diff, introspect};

const SCHEMA: &str = include_str!("fixtures/prisma/schema.prisma");
const DOMAIN: &str = include_str!("fixtures/prisma/domain.prisma");
const MIGRATION: &str = include_str!("fixtures/prisma/migration.sql");

/// What the database holds of tables, column types, indexes and constraints. Defaults,
/// comments and nullability are left out: those a converted schema may add or change.
fn shape(client: &mut Client) -> BTreeSet<String> {
    let queries = [
        "SELECT format('%s.%s %s %s %s %s %s', table_name, column_name, udt_name, \
         character_maximum_length, numeric_precision, numeric_scale, datetime_precision) \
         FROM information_schema.columns WHERE table_schema = 'public'",
        "SELECT pg_get_indexdef(indexrelid) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         WHERE c.relnamespace = 'public'::regnamespace",
        "SELECT conrelid::regclass::text || ' ' || conname || ' ' || pg_get_constraintdef(oid) \
         FROM pg_constraint WHERE connamespace = 'public'::regnamespace AND contype <> 'n'",
        "SELECT format('%s %s', attrelid::regclass, attname) FROM pg_attribute \
         WHERE attgenerated = 's' AND attrelid::regclass::text = 'posts'",
    ];
    queries
        .iter()
        .flat_map(|q| client.query(*q, &[]).unwrap())
        .map(|row| row.get::<_, String>(0))
        .collect()
}

#[test]
fn an_imported_prisma_schema_keeps_the_tables_prismas_migration_made() {
    let Ok(url) = std::env::var("UDB_PG_URL") else {
        eprintln!("UDB_PG_URL is not set: skipping the PostgreSQL test prisma_import");
        return;
    };
    let config: Config = url.parse().unwrap();
    let database = format!("udb_test_prisma_import_{}", std::process::id());
    let mut admin = config.connect(NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .unwrap();
    let mut client = config.clone().dbname(&database).connect(NoTls).unwrap();
    client.batch_execute(MIGRATION).unwrap();
    let before = shape(&mut client);

    let files = [
        ("schema.prisma".to_string(), SCHEMA.to_string()),
        ("domain.prisma".to_string(), DOMAIN.to_string()),
    ];
    let imported = udb_schema::prisma::import(&files).unwrap();
    let schema = udb_schema::parse(&imported.schema).unwrap();
    let plan = diff::plan(
        &desired(&schema).unwrap(),
        &introspect::state(&mut client).unwrap(),
        false,
    )
    .unwrap();
    let all = plan.statements.join(";\n");

    // Nothing to create or drop at the level of tables and columns.
    for statement in &plan.statements {
        for word in [
            "CREATE TABLE",
            "DROP TABLE",
            "ADD COLUMN",
            "DROP COLUMN",
            "DROP CONSTRAINT",
            "ADD CONSTRAINT",
            "DROP TYPE",
            "CREATE TYPE",
            "RENAME",
        ] {
            assert!(!statement.contains(word), "{word}: {statement}\n\n{all}");
        }
        // A column's nullability changes only for a list: Prisma Migrate makes those without
        // NOT NULL, and udb's `T[]` has it (the importer says so in a note).
        if statement.contains("SET NOT NULL") || statement.contains("DROP NOT NULL") {
            assert!(
                statement.ends_with("ALTER COLUMN \"tags\" SET NOT NULL")
                    || statement.ends_with("ALTER COLUMN \"labels\" SET NOT NULL"),
                "{statement}"
            );
        }
    }
    assert!(
        imported
            .notes
            .iter()
            .any(|n| n.contains("`User.tags`") && n.contains("NOT NULL")),
        "{:?}",
        imported.notes
    );
    // An index is dropped only to be made again under its own name: a shaped index whose
    // definition the database holds without udb's comment (adoption records it instead).
    for statement in plan
        .statements
        .iter()
        .filter(|s| s.starts_with("DROP INDEX"))
    {
        let name = statement.rsplit('.').next().unwrap();
        assert!(
            all.contains(&format!("CREATE INDEX {name} ON")),
            "{statement}\n\n{all}"
        );
    }
    // The one change reported as data loss is the same type spelled two ways:
    // `timestamptz(6)` is PostgreSQL's default precision, which udb writes `Timestamp`.
    assert_eq!(
        plan.destructive,
        vec![
            "change users.seenAt from timestamp(6) with time zone to timestamp with time zone"
                .to_string()
        ]
    );

    // Pushed, the plan leaves every column type, index and constraint as Prisma made it.
    let mut transaction = client.transaction().unwrap();
    if let Err(error) = introspect::apply(&mut transaction, &plan) {
        panic!("{error:?}\n{all}");
    }
    transaction.commit().unwrap();
    let after = shape(&mut client);
    assert_eq!(
        before.symmetric_difference(&after).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "{all}"
    );
    // And the defaults Prisma's client filled itself are now the database's.
    client
        .batch_execute(
            "INSERT INTO users (email, handle, tags) VALUES ('a@example.com', 'a', '{}');
             INSERT INTO posts (author_id, title, body, labels) SELECT id, 'T', 'B', '{}' FROM users",
        )
        .unwrap();
    let row = client
        .query_one(
            "SELECT id::text, number, slug, search_document::text FROM posts",
            &[],
        )
        .unwrap();
    assert_eq!(row.get::<_, i32>(1), 1);
    assert!(row.get::<_, String>(2).starts_with("p_"));
    assert_eq!(row.get::<_, String>(3), "'b':2 't':1");
    std::mem::drop(client);
    admin
        .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .unwrap();
}
