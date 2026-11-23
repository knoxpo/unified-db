//! The structured search request over the mutual-TLS wire, for an admin and for a reader
//! who was never granted the table.
mod support;

use db_client::ClientError;
use db_core::{
    Error, SearchFacet, SearchFilter, SearchIndex, SearchRequest, SearchSort, StoragePolicy, Value,
    wire::Operation,
};
use support::{Running, receipt, row, table};

#[test]
fn search_request_returns_hits_totals_and_facets_and_respects_grants() {
    let running = Running::new();
    let mut admin = running.client("admin");
    receipt(
        admin
            .execute(
                None,
                "search-schema",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    receipt(
        admin
            .execute(
                None,
                "search-index",
                Operation::CreateSearchIndex {
                    table: "records".into(),
                    index: SearchIndex::new("text", [("secret".into(), 1.0)]),
                },
            )
            .unwrap(),
    );
    let rows: Vec<_> = [
        ("a", "cotton twill"),
        ("b", "cotton denim"),
        ("c", "linen twill"),
        ("d", "cotton cotton"),
    ]
    .into_iter()
    .map(|(id, text)| Operation::Insert {
        table: "records".into(),
        row: row(id, text),
    })
    .collect();
    admin.atomic_batch("search-rows", rows).unwrap();

    let request = SearchRequest {
        table: "records".into(),
        index: "text".into(),
        query: "cotton".into(),
        filters: vec![SearchFilter::In {
            field: "id".into(),
            values: ["a", "b", "d"].map(|id| Value::Text(id.into())).to_vec(),
        }],
        facets: vec![SearchFacet::Terms {
            field: "id".into(),
            size: 2,
        }],
        sort: SearchSort::Score,
        offset: 0,
        limit: Some(2),
        after: None,
        highlight: Some(vec![]),
        stats: vec!["id".into()],
        snippets: None,
        distinct: None,
    };
    let response = admin.search(None, request.clone()).unwrap();
    assert_eq!(response.total, 3);
    assert_eq!(response.hits.len(), 2);
    assert_eq!(response.hits[0].key, vec![Value::Text("d".into())]);
    assert!(response.hits[0].score > response.hits[1].score);
    assert_eq!(response.facets[0].buckets.len(), 2);
    assert_eq!(response.facets[0].other_values, 1);
    // Statistics cross the protocol and describe every match, not the page.
    assert_eq!(response.stats.len(), 1);
    assert_eq!(response.stats[0].count, 3);
    assert_eq!(response.stats[0].min, Value::Text("a".into()));
    assert_eq!(response.stats[0].max, Value::Text("d".into()));
    assert_eq!(response.stats[0].sum, Value::Null);
    assert_eq!(
        response.facets[0]
            .buckets
            .iter()
            .map(|b| b.count)
            .sum::<u64>(),
        2
    );

    // Suggestions cross the protocol: `cotton` is in three rows, counted once per row.
    assert_eq!(
        admin
            .suggest(None, "records", "text", None, "co", 5)
            .unwrap(),
        [db_core::SearchSuggestion {
            term: "cotton".into(),
            documents: 3,
        }]
    );
    let mut denied = running.client("reader");
    assert!(matches!(
        denied.suggest(None, "records", "text", None, "co", 5),
        Err(ClientError::Database(Error::Denied))
    ));

    // The reader identity has no grant on this table: denied, nothing counted.
    let mut reader = running.client("reader");
    assert!(matches!(
        reader.search(None, request),
        Err(ClientError::Database(Error::Denied))
    ));
}

#[test]
fn settings_update_and_defaults_cross_the_wire() {
    use db_core::{PrefixMode, RankingRule, SearchSettings};
    let running = Running::new();
    let mut admin = running.client("admin");
    receipt(
        admin
            .execute(
                None,
                "settings-schema",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    receipt(
        admin
            .execute(
                None,
                "settings-index",
                Operation::CreateSearchIndex {
                    table: "records".into(),
                    index: SearchIndex::new("text", [("secret".into(), 1.0)]),
                },
            )
            .unwrap(),
    );
    let rows: Vec<_> = [
        ("a", "cottan twill"),
        ("b", "plain cotton denim"),
        ("c", "linen twill"),
    ]
    .into_iter()
    .map(|(id, text)| Operation::Insert {
        table: "records".into(),
        row: row(id, text),
    })
    .collect();
    admin.atomic_batch("settings-rows", rows).unwrap();

    let mut settings = SearchSettings {
        prefix: PrefixMode::Last,
        ranking: vec![RankingRule::Typo],
        default_limit: Some(1),
        default_highlight: vec!["secret".into()],
        ..SearchSettings::default()
    };
    settings.typo.enabled = true;
    settings.snippets.insert("secret".into(), 2);
    let update = |settings: SearchSettings| Operation::UpdateSearchSettings {
        table: "records".into(),
        index: "text".into(),
        settings,
    };
    // Only an administrator may change settings, and a rejected update changes nothing.
    let mut reader = running.client("reader");
    assert!(matches!(
        reader.execute(None, "settings-denied", update(settings.clone())),
        Err(ClientError::Database(Error::Denied))
    ));
    let mut invalid = settings.clone();
    invalid.default_limit = Some(0);
    assert!(matches!(
        admin.execute(None, "settings-invalid", update(invalid)),
        Err(ClientError::Database(Error::Validation(_)))
    ));
    let bare: SearchRequest =
        serde_json::from_str(r#"{"table":"records","index":"text","query":"cotton"}"#).unwrap();
    assert!(matches!(
        admin.search(None, bare.clone()),
        Err(ClientError::Database(Error::Validation(_)))
    ));
    receipt(
        admin
            .execute(None, "settings-update", update(settings))
            .unwrap(),
    );

    // A request that names only the query uses the stored page size, highlight, snippet,
    // typo tolerance and ranking: the unedited word ranks first of the two matches.
    let response = admin.search(None, bare).unwrap();
    assert_eq!(response.total, 2);
    assert_eq!(response.hits.len(), 1);
    let hit = &response.hits[0];
    assert_eq!(hit.key, vec![Value::Text("b".into())]);
    assert_eq!(hit.highlights[0].ranges, [(6, 12)]);
    assert_eq!((hit.snippets[0].start, hit.snippets[0].end), (0, 12));
    assert_eq!(hit.snippets[0].ranges, [(6, 12)]);
}
