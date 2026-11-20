//! Run the same probe against old and new cores to check WAL/checkpoint compatibility.
use db_core::{AccessPolicy, Database, Row, Value};
use std::{error::Error, path::Path};

fn document(id: i64, revision: i64) -> Row {
    let changed = id == 0 && revision > 0;
    Row::from([
        ("id".into(), Value::Int(id)),
        (
            "bucket".into(),
            Value::Int(if changed { 10 + revision } else { id % 2 }),
        ),
        (
            "title".into(),
            Value::Text(if changed {
                format!("cotton revised{revision}")
            } else if id % 2 == 0 {
                "cotton fabric".into()
            } else {
                "linen fabric".into()
            }),
        ),
        (
            "attrs".into(),
            Value::Json(
                serde_json::json!({"n": if changed { 100 + revision } else { id }, "$serde_json::private::Number": "kept"}),
            ),
        ),
        (
            "amount".into(),
            Value::Decimal {
                coefficient: i128::from(125 + id + if changed { revision } else { 0 }),
                scale: 2,
            },
        ),
    ])
}

fn verify(db: &Database, revision: i64) -> Result<(), Box<dyn Error>> {
    db.check_integrity()?;
    let admin = db.admin_session("compat");
    assert!(
        db.lookup_receipt(&admin, "data")?
            .is_some_and(|receipt| receipt.durable)
    );
    let catalog = db.begin(&admin)?;
    assert!(catalog.admin_catalog()?.schemas.values().any(|versions| {
        versions
            .values()
            .any(|schema| schema["required"] == serde_json::json!(["n"]))
    }));
    catalog.rollback()?;
    let mut tx = db.begin(&db.session("reader", "compat"))?;
    for id in 0..4 {
        assert_eq!(
            tx.get("docs", &vec![Value::Int(id)])?.unwrap().values(),
            document(id, revision)
        );
    }
    let value = if revision > 0 { 100 + revision } else { 0 };
    assert_eq!(
        tx.lookup_index("docs", "json_idx", &vec![Value::Int(value)])?
            .rows[0]
            .values(),
        document(0, revision)
    );
    let bucket = if revision > 0 { 10 + revision } else { 0 };
    let rows = tx.lookup_index("docs", "bucket_idx", &vec![Value::Int(bucket)])?;
    assert_eq!(rows.rows.len(), if revision > 0 { 1 } else { 2 });
    let mut ids: Vec<_> = tx
        .search("docs", "text_idx", "cotton", 20)?
        .hits
        .iter()
        .map(|hit| hit.key.clone())
        .collect();
    ids.sort_by(|a, b| a[0].compare(&b[0]).unwrap());
    assert_eq!(ids, vec![vec![Value::Int(0)], vec![Value::Int(2)]]);
    let graph = tx.traverse("links", &vec![Value::Int(0)], 1, false)?;
    assert_eq!(
        graph
            .rows
            .iter()
            .map(|row| row.fields["id"].value().clone())
            .collect::<Vec<_>>(),
        vec![Value::Int(0), Value::Int(2)]
    );
    assert_eq!(
        db_sql::execute(&mut tx, "SELECT COUNT(*) AS n FROM docs", &[])?.rows,
        vec![vec![Value::Int(4)]]
    );
    assert!(tx.scan("volatile_rows")?.rows.is_empty());
    tx.rollback()?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, directory, revision] = args.as_slice() else {
        return Err(
            "usage: write_format_probe create|verify|update|checkpoint DIRECTORY REVISION".into(),
        );
    };
    let revision: i64 = revision.parse()?;
    if !(0..=10).contains(&revision) {
        return Err("revision 0..10 required".into());
    }
    let path = Path::new(directory);
    if mode == "create" && (revision != 0 || path.exists()) {
        return Err("create requires revision zero and a fresh path".into());
    }
    if mode != "create" && !path.is_dir() {
        return Err("existing database required".into());
    }
    let db = Database::open(path, [82; 32])?;
    let admin = db.admin_session("compat");
    match mode.as_str() {
        "create" => {
            let mut tx = db.begin(&admin)?;
            for sql in [
                "CREATE JSON SCHEMA Attributes VERSION 1 AS '{\"type\":\"object\",\"required\":[\"n\"],\"properties\":{\"n\":{\"type\":\"integer\"}}}'",
                "CREATE TABLE sources (id INTEGER PRIMARY KEY)",
                "CREATE TABLE docs (id INTEGER PRIMARY KEY, bucket INTEGER NOT NULL, title TEXT NOT NULL, attrs JSON<Attributes@1> NOT NULL, amount DECIMAL(20,2) NOT NULL)",
                "CREATE EDGE TYPE links (id INTEGER PRIMARY KEY, src INTEGER NOT NULL, dst INTEGER NOT NULL) FROM sources(src) TO docs(dst)",
                "CREATE INDEX bucket_idx ON docs (bucket)",
                "CREATE INDEX json_idx ON docs (JSON_VALUE(attrs, '$.n' RETURNING INTEGER))",
                "CREATE FULLTEXT INDEX text_idx ON docs (title)",
                "CREATE TABLE volatile_rows (id INTEGER PRIMARY KEY, body TEXT NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
            ] {
                db_sql::execute(&mut tx, sql, &[])?;
            }
            for table in ["sources", "docs", "links", "volatile_rows"] {
                tx.grant(
                    "reader",
                    "compat",
                    table,
                    AccessPolicy {
                        read: true,
                        ..Default::default()
                    },
                )?;
            }
            tx.commit("schema")?;
            let mut tx = db.begin(&admin)?;
            for id in 0..2 {
                tx.insert("sources", Row::from([("id".into(), Value::Int(id))]))?;
            }
            for id in 0..4 {
                tx.insert("docs", document(id, 0))?;
                tx.insert(
                    "links",
                    Row::from([
                        ("id".into(), Value::Int(id)),
                        ("src".into(), Value::Int(id % 2)),
                        ("dst".into(), Value::Int(id)),
                    ]),
                )?;
            }
            tx.commit("data")?;
            let mut tx = db.begin(&admin)?;
            tx.insert(
                "volatile_rows",
                Row::from([
                    ("id".into(), Value::Int(1)),
                    ("body".into(), Value::Text("volatile_canary".into())),
                ]),
            )?;
            tx.commit("volatile")?;
            db.checkpoint(&admin)?;
        }
        "verify" => verify(&db, revision)?,
        "update" => {
            if revision == 0 {
                return Err("update requires a positive revision".into());
            }
            verify(&db, revision - 1)?;
            let mut tx = db.begin(&admin)?;
            tx.put("docs", document(0, revision))?;
            tx.commit(format!("revision-{revision}"))?;
        }
        "checkpoint" => {
            verify(&db, revision)?;
            db.checkpoint(&admin)?;
        }
        _ => return Err("unsupported probe mode".into()),
    }
    println!("{mode} revision {revision}: passed");
    Ok(())
}
