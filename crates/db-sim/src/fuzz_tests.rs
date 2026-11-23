//! Bounded deterministic fuzz smoke tests. These complement, not replace,
//! coverage-guided fuzzing and independent security review.
use crate::Seeded;
use db_core::{Database, Value, wire};
use std::{
    io::Cursor,
    panic::{AssertUnwindSafe, catch_unwind},
};

#[test]
fn parser_fuzz_smoke_4096_seeded_queries_never_panics_or_writes() {
    let db = Database::memory().unwrap();
    let session = db.admin_session("fuzz-tenant");
    let fragments = [
        "1",
        "NULL",
        "TRUE",
        "FALSE",
        "'x'",
        "$1",
        "?",
        "(",
        ")",
        "+",
        "-",
        "*",
        "/",
        "=",
        ",",
        "AND",
        "OR",
        "NOT",
        "JSON_VALUE",
        "SEARCH_MATCH",
        "GRAPH_EXISTS",
        "CURRENT_TENANT_ID",
        "COUNT",
        "FROM",
        "WHERE",
        "LIMIT",
        "--",
        "/*",
        "*/",
        "'",
        "\0",
        "\u{202e}",
    ];
    for seed in 1..=4_096 {
        let mut random = Seeded::new(seed);
        let mut sql = String::from("SELECT ");
        for _ in 0..(1 + random.choose(64)) {
            sql.push_str(fragments[random.choose(fragments.len())]);
            sql.push(' ');
        }
        let mut tx = db.begin(&session).unwrap();
        let result = catch_unwind(AssertUnwindSafe(|| {
            db_sql::execute(&mut tx, &sql, &[Value::Int(seed as i64)])
        }));
        assert!(result.is_ok(), "parser panic at seed {seed}: {sql:?}");
        assert!(
            !tx.has_writes(),
            "read-only fuzz query staged a mutation: seed {seed}"
        );
    }
    for sql in [
        "COPY records TO '/tmp/database-fuzz-export'",
        "SELECT pg_read_file('/etc/passwd')",
        "SELECT read_csv('/etc/passwd')",
        "CREATE FUNCTION bypass() RETURNS TEXT AS '/tmp/plugin' LANGUAGE C",
        "SELECT 1; DELETE FROM records",
        "ATTACH DATABASE '/tmp/other' AS other",
        "DROP TABLE records CASCADE",
    ] {
        let mut tx = db.begin(&session).unwrap();
        assert!(
            db_sql::execute(&mut tx, sql, &[]).is_err(),
            "dangerous unsupported syntax accepted: {sql}"
        );
        assert!(!tx.has_writes());
    }
    let deeply_nested = format!("SELECT {}1{}", "(".repeat(256), ")".repeat(256));
    assert!(db_sql::execute(&mut db.begin(&session).unwrap(), &deeply_nested, &[]).is_err());
}

#[test]
fn framed_protocol_fuzz_smoke_4096_seeded_frames_are_bounded() {
    for seed in 1..=4_096 {
        let mut random = Seeded::new(seed);
        let length = match random.choose(4) {
            0 => 0,
            1 => (wire::MAX_FRAME as u32).saturating_add(1 + random.choose(1000) as u32),
            _ => random.choose(512) as u32,
        };
        let mut frame = length.to_be_bytes().to_vec();
        frame.extend((0..random.choose(512)).map(|_| random.next_u64() as u8));
        let result = catch_unwind(|| wire::read_frame::<wire::Request>(&mut Cursor::new(frame)));
        assert!(result.is_ok(), "frame decoder panic at seed {seed}");
        if length == 0 || length as usize > wire::MAX_FRAME {
            assert!(
                result.unwrap().is_err(),
                "invalid frame length accepted: seed {seed}"
            );
        }
    }
    let request = wire::Request {
        version: wire::VERSION,
        request_id: "valid".into(),
        transaction: None,
        deadline_ms: None,
        operation: wire::Operation::Begin,
    };
    let mut bytes = Vec::new();
    wire::write_frame(&mut bytes, &request).unwrap();
    let decoded: wire::Request = wire::read_frame(&mut Cursor::new(bytes)).unwrap();
    assert_eq!(decoded.request_id, "valid");
    assert_eq!(decoded.version, wire::VERSION);
}

#[test]
fn schema_fuzz_smoke_4096_seeded_definitions_fail_safely() {
    let keywords = [
        "type",
        "required",
        "properties",
        "additionalProperties",
        "enum",
        "minimum",
        "maximum",
        "items",
        "minItems",
        "maxItems",
        "$ref",
        "$defs",
        "format",
        "unsupportedValidationKeyword",
    ];
    let values = [
        serde_json::json!(null),
        serde_json::json!(true),
        serde_json::json!(false),
        serde_json::json!("integer"),
        serde_json::json!([]),
        serde_json::json!({}),
        serde_json::json!(-1),
        serde_json::json!(["x"]),
        serde_json::json!("https://invalid.example/schema"),
    ];
    for seed in 1..=4_096 {
        let mut random = Seeded::new(seed);
        let mut schema = serde_json::Map::new();
        for _ in 0..(1 + random.choose(8)) {
            schema.insert(
                keywords[random.choose(keywords.len())].into(),
                values[random.choose(values.len())].clone(),
            );
        }
        let mut instance = values[random.choose(values.len())].clone();
        for _ in 0..random.choose(70) {
            instance = serde_json::json!([instance]);
        }
        let schema = serde_json::Value::Object(schema);
        assert!(
            catch_unwind(|| db_core::validate_json_schema(&schema, &instance)).is_ok(),
            "schema validator panic at seed {seed}"
        );
    }
    assert!(
        db_core::validate_json_schema(
            &serde_json::json!({"pattern": ".*"}),
            &serde_json::json!("x")
        )
        .is_err()
    );
    assert!(
        db_core::validate_json_schema(
            &serde_json::json!({"$ref": "https://invalid.example/schema"}),
            &serde_json::Value::Null
        )
        .is_err()
    );
    let recursive =
        serde_json::json!({"$defs":{"cycle":{"$ref":"#/$defs/cycle"}},"$ref":"#/$defs/cycle"});
    assert!(db_core::validate_json_schema(&recursive, &serde_json::Value::Null).is_err());
}

#[test]
fn duplicate_json_keys_are_rejected_at_text_sql_and_wire_boundaries() {
    assert!(db_core::parse_json(r#"{"outer":{"x":1,"x":2}}"#).is_err());
    let db = Database::memory().unwrap();
    let session = db.admin_session("tenant");
    for sql in [
        r#"SELECT CAST('{"x":1,"x":2}' AS JSON)"#,
        r#"SELECT JSON '{"x":1,"x":2}'"#,
    ] {
        assert!(
            db_sql::execute(&mut db.begin(&session).unwrap(), sql, &[]).is_err(),
            "duplicate JSON keys accepted through SQL: {sql}"
        );
    }
    let json = br#"{"version":1,"request_id":"duplicate","transaction":null,"operation":{"Insert":{"table":"x","row":{"payload":{"Json":{"x":1,"x":2}}}}}}"#;
    let mut frame = (json.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(json);
    assert!(wire::read_frame::<wire::Request>(&mut Cursor::new(frame)).is_err());
}

#[test]
fn arbitrary_precision_numbers_preserve_numeric_identity_and_schema_type() {
    let full = format!("1{}", "0".repeat(100));
    let a = db_core::parse_json(&full).unwrap();
    let same = db_core::parse_json("1e100").unwrap();
    let different = db_core::parse_json(&format!("1{}1", "0".repeat(99))).unwrap();
    assert!(db_core::json_contains(&a, &same));
    assert!(!db_core::json_contains(&a, &different));
    let schema = serde_json::json!({"type":"integer","minimum":same});
    assert!(db_core::validate_json_schema(&schema, &a).is_ok());
    assert!(db_core::validate_json_schema(&schema, &different).is_ok());
    assert!(db_core::validate_json_schema(&serde_json::json!({"enum":[a]}), &different).is_err());
    assert!(!db_core::json_contains(
        &db_core::parse_json("0.0000001").unwrap(),
        &db_core::parse_json("0.000001").unwrap()
    ));
}

#[test]
fn json_enum_and_membership_preserve_nested_array_order() {
    let ordered = serde_json::json!([1, 2]);
    let reversed = serde_json::json!([2, 1]);
    // Containment intentionally treats arrays as unordered; equality does not.
    assert!(db_core::json_contains(&ordered, &reversed));
    assert!(
        db_core::validate_json_schema(&serde_json::json!({"enum":[ordered]}), &reversed).is_err()
    );
    let db = Database::memory().unwrap();
    let session = db.admin_session("tenant");
    let result = db_sql::execute(
        &mut db.begin(&session).unwrap(),
        "SELECT JSON_MEMBER($1, $2)",
        &[
            Value::Json(serde_json::json!([[1, 2]])),
            Value::Json(reversed),
        ],
    )
    .unwrap();
    assert_eq!(result.rows, vec![vec![Value::Bool(false)]]);
}
