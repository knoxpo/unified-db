#![no_main]
use db_core::{
    Column, DataType, Database, IndexState, OrderedIndex, Row, SearchFacet, SearchFilter,
    SearchIndex, StoragePolicy, Table, Value,
};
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
            // Every stored setting on, so each input also runs tolerance, prefixes,
            // ranking rules, custom ranking and snippets.
            let settings = &mut index.settings;
            settings.typo.enabled = true;
            settings.typo.exempt_words.insert("wool".into());
            settings.prefix = db_core::PrefixMode::Last;
            settings.ranking = vec![
                db_core::RankingRule::Typo,
                db_core::RankingRule::Attribute,
                db_core::RankingRule::Proximity,
                db_core::RankingRule::Exactness,
                db_core::RankingRule::Score,
            ];
            settings.custom_ranking = vec![db_core::CustomRank {
                field: "id".into(),
                descending: true,
            }];
            settings.snippets.insert("title".into(), 2);
            tx.create_search_index("docs", index).unwrap();
        }
        // Lets the id filter below narrow candidates through the ordered index.
        tx.create_index(
            "docs",
            OrderedIndex {
                name: "by_id".into(),
                columns: vec!["id".into()],
                unique: false,
                state: IndexState::Ready,
            },
        )
        .unwrap();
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
// stack or stage a write. The first byte also picks an id filter and a histogram width, and
// the text is offered as a suggest prefix.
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
    let lower = i64::from(*selector >> 2) % 8 - 1;
    let response = tx.search_request(&db_core::SearchRequest {
        table: "docs".into(),
        index: index.into(),
        query: query.into(),
        filters: vec![SearchFilter::Range {
            field: "id".into(),
            lower: Some((Value::Int(lower), *selector & 0x80 != 0)),
            upper: None,
        }],
        facets: vec![SearchFacet::Histogram {
            field: "id".into(),
            interval: 1 + i64::from(*selector >> 5),
        }],
        sort: db_core::SearchSort::Score,
        offset: 0,
        limit: Some(10),
        after: None,
        highlight: Some(vec!["title".into()]),
        stats: vec!["id".into(), "title".into()],
        snippets: None,
        distinct: None,
    });
    if let Ok(response) = response {
        // Every summary describes the filtered matches, none of which has a NULL here.
        let bucketed: u64 = response.facets[0].buckets.iter().map(|b| b.count).sum();
        assert_eq!(bucketed, response.total, "histogram total");
        assert!(response.stats.iter().all(|s| s.count == response.total));
        assert!(response.hits.iter().all(|h| match h.hit.key[0] {
            Value::Int(id) => id > lower || (id == lower && *selector & 0x80 != 0),
            _ => false,
        }));
    }
    if let Ok(suggestions) = tx.search_suggest("docs", index, None, query, 10) {
        assert!(suggestions.iter().all(|s| (1..=6).contains(&s.documents)));
    }
    assert!(!tx.has_writes(), "search staged writes");
    tx.rollback().unwrap();
});
