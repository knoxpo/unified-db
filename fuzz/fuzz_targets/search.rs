#![no_main]
use db_core::{Column, DataType, Database, Row, SearchIndex, StoragePolicy, Table, Value};
use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;

const ANALYZERS: [&str; 4] = ["unicode_v1", "folded_v1", "english_v1", "german_v1"];

/// One table with the same text under four analyzers; the first input byte picks one.
fn fixture() -> &'static Database {
    static DATABASE: OnceLock<Database> = OnceLock::new();
    DATABASE.get_or_init(|| {
        let db = Database::memory().unwrap();
        let mut tx = db.begin(&db.admin_session("fuzz")).unwrap();
        let column = |name: &str, data_type| Column {
            name: name.into(),
            data_type,
            nullable: false,
        };
        tx.create_table(Table::new(
            "docs",
            vec![column("id", DataType::Int), column("title", DataType::Text)],
            vec!["id".into()],
            StoragePolicy::MemoryOnly,
        ))
        .unwrap();
        for analyzer in ANALYZERS {
            let mut index = SearchIndex::new(analyzer, [("title".into(), 1.0)]);
            index.analyzer = analyzer.into();
            index.stop_words.insert("the".into());
            index
                .synonyms
                .insert("flax".into(), ["linen".to_owned()].into_iter().collect());
            tx.create_search_index("docs", index).unwrap();
        }
        tx.commit("fuzz-schema").unwrap();
        let mut tx = db.begin(&db.admin_session("fuzz")).unwrap();
        for (id, title) in [
            "cotton twill",
            "The Café crème",
            "running runners ran",
            "linen denim cotton",
            "Ångström ﬁancée naïve",
            "wool woolen cottons",
        ]
        .into_iter()
        .enumerate()
        {
            tx.insert(
                "docs",
                Row::from([
                    ("id".into(), Value::Int(id as i64)),
                    ("title".into(), Value::Text(title.into())),
                ]),
            )
            .unwrap();
        }
        tx.commit("fuzz-rows").unwrap();
        db
    })
}

// Any query text must either be answered or rejected; it must never panic, overflow the
// stack or stage a write.
fuzz_target!(|data: &[u8]| {
    let Some((selector, rest)) = data.split_first() else {
        return;
    };
    let Ok(query) = std::str::from_utf8(rest) else {
        return;
    };
    let db = fixture();
    let mut tx = db.begin(&db.admin_session("fuzz")).unwrap();
    let index = ANALYZERS[usize::from(*selector) % ANALYZERS.len()];
    let _ = tx.search_request(&db_core::SearchRequest {
        table: "docs".into(),
        index: index.into(),
        query: query.into(),
        filters: vec![],
        facets: vec![],
        sort: db_core::SearchSort::Score,
        offset: 0,
        limit: 10,
        after: None,
        highlight: vec!["title".into()],
        stats: vec![],
    });
    assert!(!tx.has_writes(), "search staged writes");
    tx.rollback().unwrap();
});
