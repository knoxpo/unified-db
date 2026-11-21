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
        limit: 2,
        after: None,
        highlight: vec![],
        stats: vec!["id".into()],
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
