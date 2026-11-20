#![no_main]
use db_core::{Database, Value};
use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;

fn fixture() -> &'static Database {
    static DATABASE: OnceLock<Database> = OnceLock::new();
    DATABASE.get_or_init(|| {
        // Durable fixture tables cannot commit on a storeless memory database.
        // ponytail: per-process temp directory, never cleaned; fuzz hosts are disposable.
        let path = std::env::temp_dir().join(format!("unified-db-fuzz-sql-{}", std::process::id()));
        let db = Database::open(path, [7; 32]).unwrap();
        let session = db.admin_session("fuzz");
        let mut tx = db.begin(&session).unwrap();
        for sql in [
            "CREATE TABLE records (id INTEGER PRIMARY KEY, n INTEGER, text TEXT, payload JSON)",
            "INSERT INTO records VALUES (1, -1, 'cotton', JSON '{\"n\":0}'), (2, 0, 'denim', JSON '{\"n\":0.00000000000000000000000000000000000001}'), (3, 9223372036854775807, 'cotton denim', JSON '{\"n\":9223372036854775807}')",
        ] {
            db_sql::execute(&mut tx, sql, &[]).unwrap();
        }
        tx.commit("fuzz-fixture").unwrap();
        db
    })
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let head = input.trim_start().to_ascii_uppercase();
    // CTEs are read-only query forms too; anything else is wrapped as a SELECT list.
    let query = if head.starts_with("SELECT ") || head.starts_with("WITH ") {
        input.to_owned()
    } else {
        format!("SELECT {input}")
    };
    let db = fixture();
    let mut tx = db.begin(&db.admin_session("fuzz")).unwrap();
    let _ = db_sql::execute(
        &mut tx,
        &query,
        &[
            Value::Int(i64::MAX),
            Value::Text("cotton".into()),
            Value::Array(vec![Value::Int(1), Value::Null, Value::Int(-1)]),
        ],
    );
    assert!(!tx.has_writes(), "SELECT staged writes");
    tx.rollback().unwrap();
});
