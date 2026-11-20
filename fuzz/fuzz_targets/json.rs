#![no_main]
use db_core::{json_contains, json_path, parse_json, validate_json_schema};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(value) = parse_json(input) else {
        return;
    };
    let encoded = serde_json::to_string(&value).unwrap();
    let decoded = parse_json(&encoded).unwrap();
    assert_eq!(value, decoded, "JSON changed during roundtrip");
    assert!(
        json_contains(&value, &value),
        "containment is not reflexive"
    );
    let _ = json_path(&value, input);
    if let Some(pair) = value.as_array().filter(|pair| pair.len() == 2) {
        let _ = validate_json_schema(&pair[0], &pair[1]);
        let _ = json_contains(&pair[0], &pair[1]);
    }
    let _ = validate_json_schema(&value, &serde_json::Value::Null);
});
