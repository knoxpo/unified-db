# Search index: integer documents in sealed blocks

Status: design, not implemented. Nothing here is measured yet; the expected effects
are estimates to be checked against the same-VM probe in `benchmarks.md`.

## Why

The postings search (`search_merged`, 2026-11-24) beats Elasticsearch and Meilisearch on
rare terms and prefixes, but loses on everything that touches many matches:

| Shape | Unified | Best other | Where the time goes today |
|---|---|---|---|
| Common term | 1.40 ms | 0.44 ms | one `Arc<str>` clone and string compare per posting during the merge |
| AND | 1.46 ms | 0.62 ms | same, on two streams |
| Typo | 1.38 ms | 0.33 ms | dictionary walk over `imbl` string keys, then the merge |
| Phrase | 5.00 ms | 0.31 ms | per candidate, `parsed.matches` walks `Derived.terms` BTreeMaps on the row |
| Filter | 2.67 ms | 0.39 ms | building an `FastSet<Identity>` of every allowed key, hashing strings |
| Facets | 5.74 ms | 0.84 ms | per match, reading the column out of the row's `BTreeMap<String, Value>` |

Each of these is a cost per match on scattered, string-keyed memory. Lucene, Tantivy and
Meilisearch avoid it the same way: within an immutable segment, documents are numbered
`0..n`, postings are sorted `u32` arrays in blocks, positions live beside the postings,
and filter or facet columns are plain arrays indexed by document number. This design
brings that layout in, without changing what search returns.

## What must not change

These hold before and after; each has a test that compares against `search_reference`.

1. **Results are identical.** Same hits, same scores to the bit, same order, same
   `matched` total, same provenance, for every query, filter, facet, sort, `after` and
   `distinct` combination. Ties stay ordered by record identity ascending.
2. **Totals stay exact.** `matched` is the exact count. Elasticsearch stops counting at
   10,000 by default and Meilisearch estimates; we do not. Counting is made cheap with
   bitsets, not dropped.
3. **One commit boundary, one snapshot.** The index is part of `State`, published with
   the commit that wrote the rows, visible to snapshots taken after it and never before.
   Savepoint restore puts it back exactly.
4. **Derived, never persisted.** Like `access`, `text_stats` and `totals`, the index is
   `#[serde(skip)]` and rebuilt at open from `records`. No WAL, snapshot or wire format
   changes. Memory-only rows reach it only through `records`, as now. A metadata commit,
   which rebuilds the access roots today, rebuilds the corpora of the tables it changed.
5. **Authorization unchanged.** The index path stays limited to callers who see the
   whole tenant corpus; restricted callers keep the current paths. Returned rows still
   go through `authorized`.
6. **Work is charged.** Every block decoded, posting counted and value read is charged
   through `charge`, so the work limit and deadlines still bound a request.

## Layout

One **corpus** per (table, tenant, search index), held in `State`:

```rust
struct State {
    // ...
    #[serde(skip)]
    search: imbl::OrdMap<Identity /* table id:tenant hex:index */, Corpus>,
}

#[derive(Clone)]
struct Corpus {
    /// Immutable, shared by every snapshot that sees them; oldest first.
    segments: imbl::Vector<Arc<Segment>>,
    /// Per segment: which documents were since deleted or rewritten.
    deleted: imbl::Vector<Tombstones>,
    /// Records written since the last seal, in today's string-keyed form.
    delta: Delta,
    /// Where each sealed record lives, to tombstone it when it is rewritten.
    located: imbl::OrdMap<Identity, (u32 /* segment */, u32 /* document */)>,
}
```

Cloning a `Corpus` is O(1) (every field is `imbl` or `Arc`), so `capture` stays O(1).

### Segment (immutable)

Built from a set of records **sorted by identity**, so document number order equals
identity order inside a segment. That keeps the tie order free inside a segment; only
equal scores from different segments compare identities.

```rust
struct Segment {
    /// Document number -> the record as stored when sealed.
    records: Box<[Arc<StoredRow>]>,
    /// Per field: sorted terms, and for each term its postings.
    fields: Box<[FieldIndex]>,
    /// Per field: length in words of each document (BM25 `dl`).
    lengths: Box<[Box<[u32]>]>,
    /// Columns read by filters, facets, sorts, distinct and custom ranking.
    columns: BTreeMap<String, Column>,
}

struct FieldIndex {
    terms: Box<[Box<str>]>,      // sorted; prefix = binary search, typo = range walk
    postings: Box<[Postings]>,   // parallel to `terms`
}

struct Postings {
    /// 128 documents per block.
    blocks: Box<[Block]>,
    /// Ascending document numbers, then occurrence counts, both per block.
    documents: Box<[u32]>,
    frequencies: Box<[u32]>,
    /// Word positions of each (document, term), delta-coded, with offsets per posting.
    positions: Box<[u32]>,
    position_starts: Box<[u32]>,
}

struct Block {
    last_document: u32,
    /// Bound inputs: the most occurrences and the shortest field in this block.
    max_frequency: u32,
    min_length: u32,
}

enum Column {
    /// Dictionary encoded: value number per document, values sorted.
    Values { dictionary: Box<[Value]>, per_document: Box<[u32]> /* u32::MAX = NULL */ },
}
```

Stored uncompressed first (`Box<[u32]>`). `// ponytail:` bit-packed blocks are the
upgrade once memory, not speed, is the limit; the block boundaries are already there.

Columns kept: every column named by the index's settings (facets, distinct, custom
ranking, default sort) and every column with a ready single-column ordered index. A
filter on any other column reads it from `records[doc]`, as today.

### Tombstones

A rewritten or deleted sealed record is marked deleted in its segment and its new
version, if any, goes to the delta. Tombstones are a bitset split into 4,096-document
chunks, `imbl::Vector<Arc<[u64; 64]>>`, so a write copies at most one 512-byte chunk
even when a savepoint shares the corpus.

### Delta

The current structure (`Totals::impacts` and the `search_merged` merge) narrowed to
records committed since the last seal. Sealing turns the delta into a segment once it
holds 4,096 records.

### Who maintains the corpus

A commit does not install the transaction's working state: it clones the latest root and
replays every written record onto it with `replace_record`, re-stamping each record's
version (so its `Arc<StoredRow>` changes). Anything a transaction built in its own
working copy, segments included, would be thrown away and rebuilt. So:

- **Only the published root maintains the corpus.** `replace_record` on the commit's
  `next` root writes the delta, tombstones and `df`, then seals and merges as thresholds
  are crossed. Segments therefore point at the published rows.
- **A transaction's working state skips corpus maintenance.** It already records what it
  wrote in `self.writes`. A search inside the transaction answers from its base corpus,
  treats every written key of that table as deleted there, and adds an overlay delta
  built on demand from the written rows. Savepoints need nothing: restoring `writes`
  restores the overlay.

Today each loaded row maintains text postings twice, once in the working copy and once in
the replay; this removes the first. `// ponytail:` the overlay is rebuilt per search, so
a transaction that writes k rows of a table and searches it s times costs O(k·s). Upgrade
to a memoized overlay invalidated by writes if a workload does that.

### Statistics

BM25 needs, per query, `n` and average length (already in `text_stats`) and exact
document frequency per term. Sealed postings still include tombstoned documents, so
document frequency is kept exact in the corpus: `df: imbl::OrdMap<Identity, u32>`
updated on every write, as `text_stats` is. The block bounds use only frequency and
length, so they stay valid bounds whatever `idf` and average length become.

### Merging

Tiered: when a tier holds 8 segments, they merge into one, dropping tombstoned
documents and renumbering in identity order. Each record is rewritten about
log8(n) times (6 at 100,000). Merges run at commit under the commit lock.
`// ponytail:` merge at commit; a 100,000-row merge stalls that commit for tens of
milliseconds. Upgrade: build the merged segment from a snapshot outside the lock and
install it under the lock, re-applying tombstones written meanwhile. Done only if the
stall shows up in the update latency probe.

## Query execution

Per segment, then across segments:

1. **Resolve terms** in each field dictionary: exact by binary search, prefix by the
   range of its literal prefix, typo by walking that range with `term.matches`, as now
   but over a sorted `Box<str>` array instead of `imbl` string keys.
2. **Match set.** For each segment build the match bitset with plain `u32` loops: OR the
   postings of a term's words, AND/OR across terms by `parsed.holds`, clear tombstones,
   AND the filter bitset. `matched` is the sum of popcounts. No scoring, no records.
3. **Phrases.** For documents in the match set, confirm from `positions` in the postings,
   not from the row.
4. **Filters.** From `columns`: compare dictionary numbers (equality, `IN`, ranges map to
   a dictionary range) into a bitset. Columns not kept fall back to the row.
5. **Facets, stats, histograms.** One pass over the match bitset incrementing
   `counts[value_number]`; values are decoded once per bucket, not per match.
6. **Top K by score.** Block-max WAND over the term postings, restricted to the match
   bitset. The threshold is the K-th kept score, carried from segment to segment. A block
   is skipped only when its bound is **strictly below** the threshold, so an equal score
   with a smaller identity in a later segment is still scored. Shares are summed in the
   same field-then-term order as `search_reference`, so floats match to the bit.
7. **Top K by column** (sort, custom ranking, default sort): select from `columns` over
   the match bitset; no row is read until the page is built.
8. **`after` and `distinct`**, which need every match ordered, use the column or score
   per document from steps 5–7 over the match bitset.
9. **Across segments and the delta**, merge the per-segment candidates by score
   descending, identity ascending, and build rows for the page only.

Within a transaction, the overlay from "Who maintains the corpus" supplies its own writes:
written keys are masked out of the base corpus's match bitsets and the overlay is searched
as one more delta, with `n`, lengths and `df` adjusted by the written rows' old and new
terms.

`NOT`, which today falls back to the old path, becomes bitset subtraction in step 2, so
`mergeable()` no longer needs to reject it.

## Expected effect (estimates, to be measured)

| Shape | Today | Expected | Why |
|---|---|---|---|
| Common term | 1.40 ms | ~0.3 ms | 50k `u32` posting loop for the count, WAND scores few blocks |
| AND | 1.46 ms | ~0.3 ms | bitset AND, then WAND |
| Typo | 1.38 ms | ~0.4 ms | sorted array dictionary walk |
| Phrase | 5.00 ms | ~0.5 ms | positions in postings, no row reads |
| Filter | 2.67 ms | ~0.4 ms | dictionary column compare into a bitset |
| Facets | 5.74 ms | ~0.6 ms | `counts[value_number]` over the match bitset |
| Load 100k | 11.9–14.4 s | unknown | postings maintained once instead of twice, and sealed into arrays instead of `imbl` inserts; load also pays storage and other indexes, so profile before claiming anything |

Rare term and prefix should stay at or under today's figures.

## Phases

Each phase ends with gates green and the VM probe re-run; stop when the numbers say so.

1. **Segments without skipping.** `Segment`, `Tombstones`, `located`, `df`, seal at
   4,096 and at open, tiered merge, maintained on the published root only, with the
   in-transaction overlay. Exhaustive scoring over the match bitset. Replaces
   `Totals::impacts`. Expected: common term, AND, typo, OR, load.
2. **Positions and columns.** Phrase confirmation from postings; dictionary columns for
   filter, facet, stats, sort, distinct. Expected: phrase, filter, facets.
3. **Block-max WAND** for top K by score.
4. **`NOT` on bitsets**, retiring the candidates path for mergeable queries.
5. **Merge outside the commit lock**, only if phase 1 shows the commit stall.

## Tests

Beside `engine/search_tests.rs`, each failing without its change:

- Every query shape, filter, facet, sort, `after` and `distinct` equals `search_reference`
  (hits, score bits, order, `matched`, provenance) with the corpus as one segment, many
  segments, segments plus delta, and with tombstones in every segment.
- Seeded write histories (insert, update, delete, rollback, savepoint restore, commits
  that cross the seal and merge thresholds, concurrent disjoint commits) leave the
  published corpus logically equal to one rebuilt from `records`: same live records,
  same per-term postings and positions, `df` equal to a recount. Segment boundaries may
  differ; results may not.
- Searches inside a transaction, before and after writes, savepoints and restores,
  equal `search_reference` on the transaction's working records.
- Every sealed document points at the published `Arc<StoredRow>` of its record.
- Ties: equal scores across two segments return in identity order, including the case
  where a block bound equals the threshold.
- A snapshot taken before a commit that seals or merges still answers from the old
  segments.
- Reopen rebuilds a corpus equal to the one before shutdown.
- Work: a broad prefix stops at the work limit; charged work covers postings and values
  read.

## Not doing

- No new dependencies (no Tantivy, no roaring crate); bitsets are `Vec<u64>`.
- No persisted index files: rebuild at open is the cost of keeping one commit boundary.
  Revisit only if open time on a large corpus is measured as a problem.
- No approximate totals or scores.
- No change to analyzers, query language or result semantics.
