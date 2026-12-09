#![no_main]
use libfuzzer_sys::fuzz_target;

// Schema source: a schema the parser accepts must print to text that parses back to the
// same model. The generator may refuse it (name collisions) but must not panic.
fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }
    let Ok(source) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(schema) = db_schema::parse(source) else {
        return;
    };
    let printed = db_schema::print(&schema);
    assert_eq!(db_schema::parse(&printed).as_ref(), Ok(&schema), "{printed}");
    let _ = db_schema::generate::typescript(&schema);
});
