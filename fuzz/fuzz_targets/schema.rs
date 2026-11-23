#![no_main]
use db_core::AdminCatalog;
use db_schema::diff::{Options, plan};
use libfuzzer_sys::fuzz_target;

// Schema source through every stage: a schema the parser accepts must print to text that
// parses back to the same model, lower to catalog tables, and plan against an empty catalog.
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
    let tables = db_schema::lower(&schema).expect("a valid schema lowers");
    assert_eq!(tables.len(), schema.models.len());
    plan(&schema, &AdminCatalog::default(), Options::default()).expect("a valid schema plans from empty");
    // Name collisions are reported, never emitted as code.
    let _ = db_schema::generate::rust(&schema);
});
