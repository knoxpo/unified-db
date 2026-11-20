//! Ordinary, bounded examples for the supported JSON Schema subset and its adapters.
use db_core::{DataType, Database, Error, Row, Value, parse_json, validate_json_schema};

#[test]
fn supported_json_schema_value_vectors() {
    let cases = [
        ("true schema", "true", "null", true),
        ("false schema", "false", "null", false),
        ("null", r#"{"type":"null"}"#, "null", true),
        (
            "null differs from string",
            r#"{"type":"null"}"#,
            r#""null""#,
            false,
        ),
        ("boolean", r#"{"type":"boolean"}"#, "true", true),
        (
            "boolean differs from integer",
            r#"{"type":"boolean"}"#,
            "1",
            false,
        ),
        ("string", r#"{"type":"string"}"#, r#""cotton""#, true),
        ("object", r#"{"type":"object"}"#, "{}", true),
        ("array", r#"{"type":"array"}"#, "[]", true),
        (
            "object differs from array",
            r#"{"type":"object"}"#,
            "[]",
            false,
        ),
        ("fractional number", r#"{"type":"number"}"#, "1.25", true),
        ("integer", r#"{"type":"integer"}"#, "12", true),
        (
            "integer decimal representation",
            r#"{"type":"integer"}"#,
            "12.0",
            true,
        ),
        (
            "integer exponent representation",
            r#"{"type":"integer"}"#,
            "12e2",
            true,
        ),
        (
            "fraction is not integer",
            r#"{"type":"integer"}"#,
            "12.5",
            false,
        ),
        (
            "arbitrary precision integer",
            r#"{"type":"integer"}"#,
            "100000000000000000000000000000000000000000000000001",
            true,
        ),
        (
            "nullable union",
            r#"{"type":["string","null"]}"#,
            "null",
            true,
        ),
        (
            "union rejects another type",
            r#"{"type":["string","null"]}"#,
            "1",
            false,
        ),
        (
            "required property",
            r#"{"required":["value"]}"#,
            r#"{"value":null}"#,
            true,
        ),
        (
            "missing required property",
            r#"{"required":["value"]}"#,
            "{}",
            false,
        ),
        (
            "typed property",
            r#"{"properties":{"value":{"type":"integer"}}}"#,
            r#"{"value":4}"#,
            true,
        ),
        (
            "wrong property type",
            r#"{"properties":{"value":{"type":"integer"}}}"#,
            r#"{"value":"4"}"#,
            false,
        ),
        (
            "additional properties default to allowed",
            r#"{"properties":{"known":true}}"#,
            r#"{"other":4}"#,
            true,
        ),
        (
            "additional properties denied",
            r#"{"properties":{"known":true},"additionalProperties":false}"#,
            r#"{"other":4}"#,
            false,
        ),
        (
            "additional property schema",
            r#"{"additionalProperties":{"type":"string"}}"#,
            r#"{"other":"four"}"#,
            true,
        ),
        (
            "additional property schema rejects",
            r#"{"additionalProperties":{"type":"string"}}"#,
            r#"{"other":4}"#,
            false,
        ),
        (
            "array lower boundary",
            r#"{"items":{"type":"integer"},"minItems":1,"maxItems":2}"#,
            "[1]",
            true,
        ),
        (
            "array upper boundary",
            r#"{"items":{"type":"integer"},"minItems":1,"maxItems":2}"#,
            "[1,2]",
            true,
        ),
        ("array below minimum", r#"{"minItems":1}"#, "[]", false),
        ("array above maximum", r#"{"maxItems":2}"#, "[1,2,3]", false),
        (
            "array item mismatch",
            r#"{"items":{"type":"integer"}}"#,
            r#"[1,"two"]"#,
            false,
        ),
        (
            "empty array has no invalid items",
            r#"{"items":false}"#,
            "[]",
            true,
        ),
        ("false item schema", r#"{"items":false}"#, "[1]", false),
        ("ordered array enum", r#"{"enum":[[1,2]]}"#, "[1,2]", true),
        (
            "reversed array is not equal",
            r#"{"enum":[[1,2]]}"#,
            "[2,1]",
            false,
        ),
        (
            "nested ordered array enum",
            r#"{"enum":[{"a":[1,2]}]}"#,
            r#"{"a":[2,1]}"#,
            false,
        ),
        (
            "numeric enum representation",
            r#"{"enum":[100.0]}"#,
            "1e2",
            true,
        ),
        (
            "large numeric enum is exact",
            r#"{"enum":[100000000000000000000000000000000000000000000000001]}"#,
            "100000000000000000000000000000000000000000000000002",
            false,
        ),
        ("inclusive minimum", r#"{"minimum":-2.5}"#, "-2.5", true),
        ("below minimum", r#"{"minimum":-2.5}"#, "-2.51", false),
        ("inclusive maximum", r#"{"maximum":2.5}"#, "2.5", true),
        ("above maximum", r#"{"maximum":2.5}"#, "2.51", false),
        (
            "exclusive minimum",
            r#"{"exclusiveMinimum":2.5}"#,
            "2.5",
            false,
        ),
        (
            "above exclusive minimum",
            r#"{"exclusiveMinimum":2.5}"#,
            "2.51",
            true,
        ),
        (
            "exclusive maximum",
            r#"{"exclusiveMaximum":2.5}"#,
            "2.5",
            false,
        ),
        (
            "below exclusive maximum",
            r#"{"exclusiveMaximum":2.5}"#,
            "2.49",
            true,
        ),
        (
            "arbitrary precision bound",
            r#"{"minimum":1e50}"#,
            "100000000000000000000000000000000000000000000000001",
            true,
        ),
        (
            "arbitrary precision below bound",
            r#"{"minimum":100000000000000000000000000000000000000000000000001}"#,
            "1e50",
            false,
        ),
        (
            "local definition",
            r##"{"$defs":{"amount":{"type":"integer","minimum":1}},"$ref":"#/$defs/amount"}"##,
            "2",
            true,
        ),
        (
            "local definition rejects",
            r##"{"$defs":{"amount":{"type":"integer","minimum":1}},"$ref":"#/$defs/amount"}"##,
            "0",
            false,
        ),
        (
            "local definition in items",
            r##"{"$defs":{"amount":{"type":"integer"}},"items":{"$ref":"#/$defs/amount"}}"##,
            "[1,2]",
            true,
        ),
        (
            "escaped local pointer",
            r##"{"$defs":{"a/b":{"type":"string"}},"$ref":"#/$defs/a~1b"}"##,
            r#""cotton""#,
            true,
        ),
        (
            "format is an annotation",
            r#"{"type":"string","format":"email"}"#,
            r#""ordinary text""#,
            true,
        ),
    ];
    let mut accepted = 0;
    for (name, schema, instance, expected) in cases {
        let result =
            validate_json_schema(&parse_json(schema).unwrap(), &parse_json(instance).unwrap());
        assert_eq!(result.is_ok(), expected, "{name}: {result:?}");
        accepted += usize::from(expected);
    }
    println!(
        "JSON value vectors: {} total, {accepted} accepted, {} rejected",
        cases.len(),
        cases.len() - accepted
    );
}

#[test]
fn schema_definition_errors_and_unsupported_subset_are_explicit() {
    let invalid = [
        r#"{"type":"date"}"#,
        r#"{"required":"value"}"#,
        r#"{"properties":[]}"#,
        r#"{"items":4}"#,
        r#"{"enum":false}"#,
        r#"{"minimum":"one"}"#,
        r#"{"minItems":-1}"#,
        r##"{"$ref":"#/$defs/missing"}"##,
    ];
    for schema in invalid {
        assert!(
            matches!(
                validate_json_schema(&parse_json(schema).unwrap(), &serde_json::Value::Null),
                Err(Error::Validation(_))
            ),
            "invalid schema accepted: {schema}"
        );
    }
    let unsupported = [
        r#"{"pattern":"cotton"}"#,
        r#"{"minLength":1}"#,
        r#"{"allOf":[true]}"#,
        r#"{"$ref":"https://example.invalid/amount"}"#,
    ];
    for schema in unsupported {
        assert!(
            matches!(
                validate_json_schema(&parse_json(schema).unwrap(), &serde_json::Value::Null),
                Err(Error::Unsupported(_))
            ),
            "unsupported schema was not explicit: {schema}"
        );
    }
    println!(
        "Schema definition vectors: {} invalid, {} unsupported",
        invalid.len(),
        unsupported.len()
    );
}

fn run(db: &Database, request: &str, sql: &str, params: &[Value]) -> db_sql::QueryResult {
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    let result = db_sql::execute(&mut tx, sql, params).unwrap();
    tx.commit(request).unwrap();
    result
}

fn records(db: &Database, table: &str) -> Vec<Vec<Value>> {
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    let result = db_sql::execute(
        &mut tx,
        &format!("SELECT id, payload FROM {table} ORDER BY id"),
        &[],
    )
    .unwrap();
    tx.rollback().unwrap();
    result.rows
}

fn amount_schema(minimum: i64, maximum: i64) -> serde_json::Value {
    serde_json::json!({
        "type":"object", "required":["value"],
        "properties":{"value":{"type":"integer","minimum":minimum,"maximum":maximum}},
        "additionalProperties":false
    })
}

fn amount_row(id: i64, value: i64) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        (
            "payload".into(),
            Value::Json(serde_json::json!({"value":value})),
        ),
    ])
}

#[test]
fn registry_versions_are_explicit_and_table_schemas_remain_pinned() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [71; 32]).unwrap();
    let first = amount_schema(0, 10);
    let second = amount_schema(11, 20);
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    tx.register_json_schema("amount", 1, first.clone()).unwrap();
    tx.commit("register-first").unwrap();
    run(
        &db,
        "table-first",
        "CREATE TABLE first_version (id INTEGER PRIMARY KEY, payload JSON<amount@1> NOT NULL)",
        &[],
    );
    run(
        &db,
        "insert-first",
        "INSERT INTO first_version VALUES (1, $1)",
        &[Value::Json(serde_json::json!({"value":5}))],
    );
    run(
        &db,
        "register-second",
        &format!("CREATE JSON SCHEMA amount VERSION 2 AS '{}'", second),
        &[],
    );
    run(
        &db,
        "table-second",
        "CREATE TABLE second_version (id INTEGER PRIMARY KEY, payload JSON<amount@2> NOT NULL)",
        &[],
    );
    run(
        &db,
        "insert-second",
        "INSERT INTO second_version VALUES (2, $1)",
        &[Value::Json(serde_json::json!({"value":15}))],
    );
    let tx = db.begin(&db.admin_session("vectors")).unwrap();
    assert_eq!(tx.json_schema("amount", 1).unwrap(), first);
    assert_eq!(tx.json_schema("amount", 2).unwrap(), second);
    assert_eq!(tx.json_schema("amount", 3), Err(Error::NotFound));
    for (name, schema) in [
        ("first_version", first.clone()),
        ("second_version", second.clone()),
    ] {
        assert_eq!(
            tx.table(name).unwrap().columns[1].data_type,
            DataType::Json {
                schema: Some(schema)
            }
        );
    }
    tx.rollback().unwrap();
    for sql in [
        "CREATE TABLE implicit_version (id INTEGER PRIMARY KEY, payload JSON<amount>)",
        "CREATE TABLE missing_version (id INTEGER PRIMARY KEY, payload JSON<amount@3>)",
    ] {
        let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
        assert!(
            db_sql::execute(&mut tx, sql, &[]).is_err(),
            "unexpected binding: {sql}"
        );
        tx.rollback().unwrap();
    }
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    assert_eq!(
        tx.register_json_schema("amount", 1, second),
        Err(Error::Constraint)
    );
    tx.rollback().unwrap();
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    assert!(tx.insert("first_version", amount_row(3, 15)).is_err());
    tx.rollback().unwrap();
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    assert!(
        db_sql::execute(
            &mut tx,
            "INSERT INTO second_version VALUES (3, $1)",
            &[Value::Json(serde_json::json!({"value":5}))]
        )
        .is_err()
    );
    tx.rollback().unwrap();
    assert_eq!(
        records(&db, "first_version"),
        vec![vec![
            Value::Int(1),
            Value::Json(serde_json::json!({"value":5}))
        ]]
    );
    assert_eq!(
        records(&db, "second_version"),
        vec![vec![
            Value::Int(2),
            Value::Json(serde_json::json!({"value":15}))
        ]]
    );
    let tx = db.begin(&db.admin_session("vectors")).unwrap();
    assert_eq!(tx.json_schema("amount", 1).unwrap(), first);
    assert!(tx.table("implicit_version").is_err());
    assert!(tx.table("missing_version").is_err());
}

#[test]
fn failed_native_and_sql_mutations_preserve_surviving_records() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [71; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    tx.register_json_schema("amount", 1, amount_schema(0, 10))
        .unwrap();
    tx.commit("register-amount").unwrap();
    run(
        &db,
        "table-stable",
        "CREATE TABLE stable (id INTEGER PRIMARY KEY, payload JSON<amount@1> NOT NULL)",
        &[],
    );
    run(
        &db,
        "insert-stable",
        "INSERT INTO stable VALUES (1, $1), (2, $2)",
        &[
            Value::Json(serde_json::json!({"value":3})),
            Value::Json(serde_json::json!({"value":4})),
        ],
    );
    let original = records(&db, "stable");
    let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
    assert!(
        tx.statement(|tx| {
            tx.put("stable", amount_row(1, 7))?;
            tx.put("stable", amount_row(2, 11))
        })
        .is_err()
    );
    assert!(!tx.has_writes());
    tx.rollback().unwrap();
    assert_eq!(records(&db, "stable"), original);
    for (sql, params) in [
        (
            "UPDATE stable SET payload = $1 WHERE id = 1",
            vec![Value::Json(serde_json::json!({"value":"three"}))],
        ),
        (
            "INSERT INTO stable VALUES (3, $1), (4, $2)",
            vec![
                Value::Json(serde_json::json!({"value":5})),
                Value::Json(serde_json::json!({"other":6})),
            ],
        ),
    ] {
        let mut tx = db.begin(&db.admin_session("vectors")).unwrap();
        assert!(db_sql::execute(&mut tx, sql, &params).is_err());
        assert!(!tx.has_writes());
        tx.rollback().unwrap();
        assert_eq!(records(&db, "stable"), original);
    }
}
