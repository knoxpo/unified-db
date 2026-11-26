# Facet counts from per-record value codes

Status: implemented in `engine.rs` and `engine/search.rs`. Where the build differs from
the first draft, this text follows the build; measured results are under Measurement.

## Problem

The "term with category counts" probe shape (100k documents, 20 categories, common term
matching about 30k) runs at a 4.4–5.3 ms median in Unified DB, against 1.5 ms for
Elasticsearch on the same Docker VM. The same term without counts runs at 1.28 ms.

Profile of `search_request_inner` on the native HEAD build (791b9ee):

| Part | Share |
|---|---|
| `search_merged`: build the stream, merge, keep all 30k matches | 46% |
| `hit_value`: read `category` from each match's row | 19% |
| `Tally::add`: count per value (FNV hash past 8 values) | 17% |
| Dropping the 30k `SearchHit`s | 10% |

Counting a match follows `Arc<StoredRow>` → `Shared<Row>` → the column map's node → the
heap strings of the column names it compares → the value's heap string, then hashes the
value. These are scattered reads, about 130 ns a match. Not cloning each hit's key and not
re-collecting the hits made no measurable difference (4.40 ms with the change and without),
so copying is not the cost. Reading the rows is.

Elasticsearch counts from a column of small per-document values, and never reads the
document. This design does the same thing inside the existing derived record data.

## Design

### 1. A value code per facetable column, in `Derived`

`derive(t, row)` already computes per-record data from the row alone, and every path that
writes or re-derives a record runs it: writes, `related.rs`, the system catalog, and
`migrations.rs` when a table definition changes. Add:

```rust
struct Derived {
    // existing fields ...
    /// One code per column of `t.columns`, in that order, for tables with a search index:
    /// the value's key encoding packed into 16 bytes when it fits, else 0.
    #[serde(skip)]
    codes: Vec<u128>,
}
```

- **Code.** `encode_key(&vec![value])` is the order-preserving encoding that
  `bucket_key` already uses. A code holds the encoding's length in the top byte and up to
  15 encoded bytes below it, so it is never 0. If the encoding is longer than 15 bytes, or
  the value is Null, Array, Json, Bytes, Decimal or Float, the code is 0 (no code).
- **Exact.** Two values have equal codes only if their encodings are equal, and so only if
  they are the same facet bucket. Nothing is hashed, so collisions cannot happen.
- **Scope.** Codes exist only for tables with a search index, which are the only tables
  facets are counted on. At 5 columns that is 80 bytes a record, inside the fixed
  1,024-byte per-record overhead that admission already adds to every record's estimate.
- **Not saved.** Codes are not written to the log, snapshots or runs, so the storage
  format is unchanged. Counting reads only the records that postings hold, and every path
  that builds postings gives those records codes: `derive` on writes and migrations, and
  `coded` when postings are rebuilt at open (`build_impacts`) or from records
  (`build_totals`). A record read from a run has no codes until then.
- **Fallback.** A match whose codes do not cover the table's columns, or whose value has
  no code, is counted from its row, so the answer stays exact either way.
- **Schema changes.** Codes follow column positions. `migrations.rs` re-derives every
  row when a table definition changes, so codes never lag a column added, dropped or
  renamed. A record whose `codes.len()` differs from `t.columns.len()` is counted from its
  row instead.

### 2. Count inside the merge when the request needs only counts

`search_request` turns off `page_only` as soon as it sees a facet. That makes
`search_merged` keep and order all 30k matches as hits, only to count them and then
drop them.

When the request asks for Terms facets only (no stats, no `distinct`, no ranking rules, no
field sort, no cursor), and the filters are fully answered by `search_filter_set`, pass the
facet columns' positions into `search_merged`:

- Keep the best `offset + limit` in the existing heap, exactly as the page-only path does.
- For each match, add its code for each facet column to a small tally keyed by `u128`
  (a short list, then an FNV map, which `Tally<K>` already supports). A match with a code
  of 0 goes to a short "uncoded" list of `Arc<StoredRow>`s, counted afterwards through
  `hit_value`.
- After the merge, decode each distinct code back to its `Value` once, from the first
  record that carried it, and merge in the uncoded counts.

This is the same work as the 1.28 ms page-only query, plus one read of an inline array
and one tally update per match. Every other request shape, and the `search_postings` and
reference paths, keep today's code unchanged.

### Why filters must be fully answered

Today `search_request` checks every filter again on the hits after the merge. Counting
inside the merge skips that second check, so it is allowed only when `search_filter_set`
returned the exact set: every filter is answered by an ordered index. Otherwise the
request takes today's path.

## Invariants and tests

These tests are in `engine/search_tests.rs`:

1. `facet_codes_follow_every_write_migration_and_reopen` checks that every record a
   posting holds carries `facet_codes(table, row)` for its current table. It runs after
   puts, a delete, a savepoint rolled back, a rolled-back transaction, a migration that
   adds a column, and a reopen. Dropping and renaming a column are not exercised; both go
   through the same re-derive in `migrations.rs`, and the length guard covers a mismatch.
2. `facet_codes_are_equal_exactly_when_buckets_are` checks that equal nonzero codes occur
   exactly when the key encodings are equal, across Null, booleans, integer extremes,
   timestamps, empty and 15-byte text, and floats and arrays (which get no code).
3. `facets_counted_while_merging_equal_counts_over_every_match` checks that buckets, total,
   hits and scores of the in-merge path equal the same request with `stats` set, which
   forces the every-match path. It covers five query shapes (term, OR, AND, phrase, prefix),
   no filter, an index-answered filter on a short value and on a long value, an unanswered
   filter, and three pages. The documents include uncommitted writes, Null, text longer
   than a code, more than 64 distinct integers, booleans, timestamps and arrays with
   repeated elements. The test also asserts that an unfiltered term query takes the
   in-merge path.

This last test exposed a bug that predates this change. With a filter no index answers,
the merged path ordered only the leading `offset + limit` hits before that filter dropped
some of them, so a page could include lower-scored hits. `search_merged` now orders every
hit when any filter is unanswered.

## Measurement

These are native A/B runs on 2026-11-26. Each build ran the 100k-document probe twice,
interleaved with the other: HEAD 1f91e3c (`hb`) against HEAD plus this change (`fc`). The
memory budget was 4 GiB, and other sessions shared the machine, so single numbers are noisy.

| Shape | HEAD p50 / p95 (µs) | With codes p50 / p95 (µs) |
|---|---|---|
| 9 term with category counts | 7273 / 17169, 4765 / 11820 | 1694 / 2801, 1656 / 2650 |
| 1 common term | 1228 / 2383, 1672 / 2734 | 802 / 1376, 831 / 1439 |
| 8 term with a category filter | 2056 / 2738, 1966 / 2572 | 1917 / 2672, 2025 / 2651 |
| Load, 100k documents | 9.9 s, 10.7 s | 9.1 s, 8.9 s |

- Category counts are about 3–4× faster, close to the page-only cost, as the design
  expected.
- The common-term difference is not from this change, which leaves that path's code
  alone; it is attributed to machine load during the HEAD runs.
- The filter shape is unchanged.
- Computing codes did not slow the load.
- In the Docker comparison of 2026-11-26 (2 CPUs, 6 GiB per container) category counts
  ran at 2.56–2.67 ms, down from 5.27–5.70 ms the day before, against 1.70 ms for
  Elasticsearch and 0.66 ms for Meilisearch (`specs/benchmarks.md`, "Search after facet
  codes").

## Limits and non-goals

- Range and histogram facets and stats still read rows. Integer codes could serve them
  later, because the encoding preserves order.
- A column whose values are all longer than 15 bytes gains nothing, though it stays correct.
- Facets on related fields, and requests that need every hit in order (cursor, distinct,
  sort), keep today's path.
- There is no global value dictionary and no cross-transaction cache, so there is no
  shared mutable state to invalidate.

## Ownership

`Derived`, `derive` and `search_merged` are transaction internals in `engine.rs`, which
the lead owns. The change touches `engine.rs`, `engine/search.rs` and
`engine/search_tests.rs` only. Nothing changes in storage or runs.

## Equality filters (2026-11-26)

"Term with a category filter" ran at about 1.9 ms natively against 0.75 ms for the same term
without the filter. Profile: 54% reading the 5,000 holders of `category = X` from the
ordered index, of which 38% was decrypting the same run blocks again on every query (range
reads never filled the block cache), and 29% walking the term's 30,000 postings against
the holder list by comparing long text keys.

Two changes:

- **Group reads fill the block cache.** `Run::group_range` reads one group (an index entry
  and the records holding it) like `range_bounds`, and keeps its first `PARTITION_BLOCKS`
  blocks (about 1 MiB) in the block cache. Scans and merges still fill nothing, and a larger
  group fills no more than that, so one read does not push out the blocks lookups use. A
  cached block is now walked in place instead of copied.
- **Common values are checked by code.** An `Equals` or `In` filter whose values all have a
  facet code, on a table with a search index, reads its index only while it holds at most a
  sixteenth of the largest one-word term's postings: the size below which a stream looks
  each allowed record up. Past that, the filter is a `CodeFilter`, answered on each posting:
  a record coded for the table's columns passes when its code is one of the filter's, and
  any other record is checked on its row. A rare value still uses index lookups.

Test: `filters_checked_by_facet_code_equal_filters_checked_on_every_row` checks that a common
value and an `In` go to codes while a rare value and a value without a code use the index.
It checks that every filtered request (five query shapes, seven filter sets including
combinations with an unanswered filter, three pages, uncommitted writes) equals the
unfiltered matches filtered on their rows, and that a record without codes is judged on its
row. `group_reads_keep_only_their_first_blocks_and_equal_plain_reads` covers the cache.

Native, interleaved, two runs each, p50 / p95 in µs; every query returned the same total and
hits as HEAD:

| Shape | HEAD | Cache fill only | Both |
|---|---|---|---|
| 8 term with a category filter | 1692 / 2255, 1914 / 2538 | 1176 / 1718, 1126 / 1662 | 843 / 1509, 760 / 1302 |
| 1 common term | 725 / 1224, 953 / 1684 | 736 / 1247, 785 / 1301 | 731 / 1237, 722 / 1211 |
| 9 term with category counts | 1431 / 2520, 1556 / 2595 | 1431 / 2356, 1512 / 2471 | 1373 / 2480, 1425 / 2327 |

In Docker the filtered query went from 2,988–3,058 µs to 1,142–1,144 µs, slightly ahead of Elasticsearch ([benchmarks.md](benchmarks.md)); category counts went from 2,560–2,674 µs to 2,007–2,054 µs.
