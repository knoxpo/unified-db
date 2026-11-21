# Query efficiency: implementation and next stages

This is an experimental engine. These changes improve specific execution paths;
they do not establish PostgreSQL parity, production capacity, or a performance
advantage over another database. All adapters continue to use one core,
canonical record model, snapshot and commit boundary. Persistence formats and
durability acknowledgement rules are unchanged by this work.

## First implementation

| Path | Previous work | Implemented algorithm | Important limit |
| --- | --- | --- | --- |
| `SELECT ... WHERE pk = value` | Scan all records for the table, then filter | Core point relation lookup for a compatible one-column key; recheck the SQL predicate | Read transactions now share a root; composite keys, expressions and mixed numeric encodings use the scan |
| `SELECT ... WHERE indexed = value AND ...` | Scan all records for the table, then filter | Exact ordered-index or composite primary-key lookup when the WHERE clause is a conjunction of type-exact column comparisons and the equalities cover the whole key; recheck the complete predicate | Single table only; a conjunct that could raise (calls, OR, column-to-column, mixed scales, volatile parameters) keeps the scan because AND evaluates both operands; no range scans or JSON-path indexes; latency not measured |
| `SELECT ... WHERE indexed > low AND indexed < high` | Scan all records for the table, then filter | Ordered-index range read over the order-preserving key encoding, after any equality prefix; recheck the complete predicate | Single table; same error-free-conjunction rule; unconstrained index columns must be NOT NULL; no primary-key ranges; work is proportional to the entries in range plus authorization; latency not measured |
| INNER / LEFT / RIGHT equality join | Compare every left/right pair | Hash the right input's compatible scalar equality keys; probe once per left row; evaluate the original equality on candidates | Expected O(L + R + K), where K includes duplicate output matches; skew and large output still cost work; inputs are materialized |
| RIGHT JOIN | Unsupported | Preserve unmatched right rows and NULL-pad every preceding source field | General ON predicates use nested loops; RIGHT UNNEST and FULL JOIN remain unsupported |
| Full-text BM25 | Recompute corpus averages and document frequencies inside each hit's scoring loop | Compute statistics once over the authorized snapshot corpus; share immutable stored postings while scoring | Corpus scan, exact phrase/prefix checks and full hit sort remain |
| Graph traversal | Scan the entire authorized edge set for every frontier vertex | Build a bounded temporary adjacency map, then inspect that vertex's candidates | Initial scan remains; general construction costs O(E log E), followed by keyed frontier lookups and reachable-edge processing |

The hash path accepts only a pure equality between opposite-side columns.
Integer/decimal keys normalize trailing decimal zeroes without multiplying
coefficients; float keys normalize signed zero. JSON, arrays and incompatible
comparison families retain the reference nested loop. This avoids suppressing
comparison errors or calls in arbitrary ON expressions. Hash keys, row-index
vectors, right-match tracking and output use the existing estimated memory
allowance. A hash estimate over half the query budget selects nested loops.
Budgets are estimates, not a hard allocator/RSS cap.

Both outer joins preserve duplicates, NULL semantics, unmatched membership and
column qualification. A WHERE filter remains after outer NULL padding. We do
not move predicates across an outer join or reorder calls/routines.

Full-text statistics never use an unauthorized tenant-wide corpus. Field-scoped
terms contribute only to their declared fields. The existing BM25 expression,
term order, deterministic key tie break and exact top-K result semantics remain.
No approximate candidate cap is used. Statistics work is charged to the query
budget rather than hidden inside a quadratic scoring loop.

Graph preprocessing follows the existing authorized scan, preserving row-policy
execution, tenant isolation, absence labels and collection conflict tracking.
Each reached endpoint is still read through the core. BFS order, first-edge
identity, cycle suppression, inbound direction, retained snapshots and the
eight-hop limit remain. The expansion budget now counts adjacency candidates;
preprocessing is charged separately to the general execution-work budget.
Traversal between different endpoint collections still makes one transition;
this work does not add heterogeneous multi-edge path composition.

## Repeatable development process

1. Define the query's observable result, NULL/error behavior, security scope,
   snapshot dependencies and volatile-data labels before choosing a shortcut.
2. Preserve a canonical scan/nested-loop or independent mathematical oracle.
   Compare rows, duplicate multiplicity, ordering when specified, labels and
   errors. Exercise own writes, old snapshots, revocation and recovery.
3. Measure the existing implementation before editing it. Use the same seed,
   fixture, limits, release build, host and durability for the changed run.
   Keep raw attempt samples and unsuccessful operations, not just averages.
4. Optimize one responsible layer. Adapters request core access paths; they
   never read storage or derived indexes directly. Charge scratch space and
   work, check cancellation, and fail explicitly when a bound is reached.
5. Run focused semantic and scaling proofs, then formatting, strict all-target
   workspace Clippy and the entire workspace suite. Preserve failures and state
   which checks actually ran. A planned or ignored check is not a pass.
6. Expand the workload only after the targeted result and boundedness pass.
   Run the performance comparison without simultaneous builds/tests. Record
   host and source identity so later changes do not inherit old results.

## Ordered next stages

### 1. Reduce remaining validation and commit scans

Read transaction setup, statement captures and savepoints now share an immutable
root. Ordinary row writes patch affected derived references rather than rebuilding
the complete access map. [Transaction overhead measurements](transaction-overhead.md)
record the controlled baseline, implementation, limitations and paired timings.

Ordinary writes and commit publication now share persistent data/index/receipt
maps and copy affected paths. Common posting sets and audit history are shared
too; explicit metadata edits can still copy their own metadata container.
[Write sharing measurements](write-sharing.md) record the implementation and
paired write/query results. Snapshot, rollback and publication invariants remain.

Constraint validation, admission accounting, expiration checks and receipt/audit
retention still scan data. Introduce incremental summaries or indexed validation
only with canonical-oracle proof, including deletion, expiry, recovery, missing
keys, hidden constraint probes and failed statement rollback. Retain conservative
conflict fences until finer read validation is independently proven. Do not
reduce isolation or acknowledge durability early to raise throughput. The commit
synchronization mutex and full checkpoint work remain separate costs.

Measure allocation/peak RSS and begin/commit costs independently across record
counts and active snapshots. Read-root sharing is proven by identity tests.
Copy-counter tests now prove that updating a 4,096-entry map/posting set or
appending audit history copies only a small path. Remaining acceptance: the
common small write avoids full validation/accounting scans without changing
canonical/index oracle results. CPU/allocation/RSS measurements remain
outstanding; current evidence measures elapsed operation latency.

### 2. Add a small physical planner for composed SQL

First rules implemented: single-table exact access selection for composite primary
keys and ready ordered indexes, and ordered-index range access (equality prefix plus
bounds on the next index column) through a core range read over the order-preserving
key encoding. Both are checked against unindexed reference scans across NULLs,
duplicates, missing keys, empty and inverted ranges, text, decimal and float keys,
row policies, field denial and own writes. That comparison caught one defect before
it was recorded as working: a prefix-only read of a composite index omitted rows
whose later index column was NULL, because such rows have no index entry; ranges
now require those columns to be NOT NULL. An INNER or LEFT join on a single column equality now fetches the inner table
through its single-column primary key or ordered index, one lookup per distinct
outer key (at most 256, exact type match, no float keys), and hands those rows to
the unchanged hash join; it is compared with scan joins over NULL, duplicate and
missing keys, mixed scales, own writes and a row limit the scan cannot meet. The
cut-over is a fixed key count because the core keeps no row counts. Typed plan
nodes, predicate pushdown below joins, join reordering, build-side choice,
composite-key and RIGHT-join index probes, merge joins,
primary-key ranges and JSON-path access remain open. The
existing benchmark has no secondary-index SQL profile, so no timing is recorded.

Represent scan, point lookup, ordered/JSON lookup, filter, join, aggregate, sort
and limit as typed plan nodes over core relations. Start with deterministic
rules and measured cardinality estimates before a broad cost search.

Extend exact access selection to composite keys and ready ordered/JSON indexes.
Push only proven safe predicates and required projections; retain dependencies
needed for policies, provenance, constraints and expression errors. Treat
routines, volatile-dependent expressions and possible errors as rewrite barriers.
Normalize RIGHT to LEFT only if qualified output and NULL semantics are preserved.
Reorder inner joins only across such barriers; never freely reorder outer joins.

Choose a smaller hash build side when it preserves the required output behavior;
choose indexed nested loops for a small outer input with a selective inner index;
add merge joins for compatible ordered streams. Gather selectivity/skew data
without leaking hidden cardinalities through unprivileged EXPLAIN.

Acceptance: randomized optimized/reference result comparisons, including empty
inputs, duplicate keys, NULLs, mixed decimal scales, failing expressions, policies,
and multi-stage outer joins; fewer inspected rows/pairs for selective workloads.

### 3. Improve full-text candidate selection and top-K

Implemented: postings-based candidate selection with the existing matcher as the
confirming step, maintained document-count and field-length statistics, partial
selection of the requested page, and one search per SQL statement. The exhaustive
scan remains the path for restricted callers and unnarrowed negations, and is the
oracle: a differential test requires bit-identical scores across terms, boolean
forms, field scopes, prefixes, phrases, limits, own writes, pinned snapshots,
index rebuild, checkpoint and reopen. Not done: lowering search to a relation for
joins, prefix expansion bounds beyond work charging, WAND pruning, and any latency
measurement. The text below is the original plan.

SQL SEARCH_MATCH/SEARCH_SCORE currently execute a search per scalar evaluation;
GRAPH_EXISTS similarly traverses per evaluation. For composed SQL, lower safe
constant-scope searches/traversals into a labeled relation or membership join
once per statement. Do not cache arbitrary routines or reuse answers across
transaction-owned writes, changed parameters, policy revocation or snapshots.

Use existing postings for Boolean intersection/union, phrase positions and
bounded prefix expansion, followed by canonical row authorization/rechecks.
NOT is a complement of the authorized snapshot universe. Restricted-corpus BM25
statistics must remain exact; caching requires snapshot, tenant, principal,
policy/security, schema and analyzer identity plus correct invalidation.

Use a bounded top-K heap with the same score/key tie ordering, reducing hit-sort
work from O(H log H) to O(H log K). Only add WAND-style score-bound pruning after
its upper bounds are proven for the exact authorized ranking model. Validate
every ranked answer against the independent exhaustive BM25 oracle.

### 4. Use maintained graph adjacency without the initial scan

The core already derives inbound/outbound adjacency entries. Read candidates
from that shared snapshot index, apply canonical edge and endpoint authorization,
and overlay transaction-owned edge inserts/updates/deletes. Preserve policy
effects, volatile absence labels and negative read/conflict dependencies before
skipping the current full authorization scan.

Acceptance: differential BFS through edge/node filters, missing endpoints,
cycles, parallel edges, both directions, own writes, old snapshots, checkpoints
and reopen. For a small reachable component, work should depend on reachable
vertices/edges plus index lookup costs, not every unrelated edge.

### 5. Stream bounded operators and qualify storage scale

Use batches/iterators between operators to reduce repeated row cloning and large
intermediates. Add bounded hash aggregation and top-K ORDER BY with exact decimal,
NULL and stable tie semantics. Spill only authorized persistence-safe durable
data into bounded encrypted temporary formats; memory-only values must never
enter a database-controlled disk spill. Until proven, reject an oversized query.

Disk-scale storage requires a separately qualified page/buffer design, recovery
and checkpoint changes. It is not achieved by raising the 256 MiB admission
budget. Keep this behind the existing crash/reopen, native storage and full-size
restore qualification gates.

## Workload matrix for a PostgreSQL comparison

Use a Rust harness with stable generated datasets and verified results. Separate
embedded core latency from server-to-server measurements with equivalent TLS,
prepared statements, connection reuse, authorization, serializable isolation,
indexes and synchronous durability. PostgreSQL full-text ranking is not assumed
to be identical to this engine's BM25; compare equivalent predicates/results
or explicitly label ranking differences.

| Dimension | Required cases |
| --- | --- |
| Data size | 1k, 10k, 100k, then larger fixtures admitted by measured host resources; vary row width |
| SELECT | Point hit/miss, composite keys, ranges, selective/nonselective filters, JSON predicates, ORDER BY/LIMIT, grouping |
| Joins | INNER/LEFT/RIGHT, 1:1 and 1:many, skewed duplicates, unmatched/NULL keys, mixed predicates, multiple joins |
| Search | Rare/common terms, AND/OR/NOT, phrase/prefix/field scopes, different top-K, restricted corpora |
| Graph | Chains, stars, cycles, disconnected components, high-degree vertices, inbound/outbound, endpoint/edge policies |
| Composition | Search-filtered joins, graph membership plus SQL predicates, JSON extraction, grouping and limits |
| Concurrency | 1, 8, 32, 128 reused connections; read-only and mixed writes; conflicts and retries reported |
| Environment | Warm/cold runs, checkpoint interference, retained snapshots, equivalent durability and verified storage |
| Metrics | p50/p95/p99, completed throughput, errors, conflicts/retries, CPU time, allocations/peak RSS, I/O and checkpoint stalls |

Keep result verification outside timed sections while keeping real query/commit
work inside. Report attempted and completed throughput. An error, truncated
candidate set or weakened contract is not a faster successful operation.

The approach follows PostgreSQL's documented separation of access paths and
join strategies, without claiming its optimizer has been reproduced:
[planner/optimizer](https://www.postgresql.org/docs/current/planner-optimizer.html),
[text indexes](https://www.postgresql.org/docs/current/textsearch-indexes.html),
[EXPLAIN](https://www.postgresql.org/docs/current/using-explain.html).

## Execution evidence

The development baseline command was run before these query edits:

```sh
cargo run --release -p db-sim --bin benchmark -- \
  --output target/query-optimization-before-20261120 \
  --rows 256 --iterations 100 --repeats 3 --warmup 10 --seed 20261120 \
  --hardware-label 'macOS ARM64 shared development host; device unverified; query optimization baseline'
```

The after-run used identical fixture options, with output
`target/query-optimization-after-20261120` and the hardware label ending in
`query optimization after`. Both runs completed 1,500/1,500 attempts without
errors. Each table value below is the middle of the three per-repeat p50 values,
not a pooled percentile or an average across unrelated workloads.

| Profile | Before median of p50s | After median of p50s | Observed ratio (before / after) |
| --- | ---: | ---: | ---: |
| SQL supplier join + key/JSON predicates | 1.670167 ms | 0.747417 ms | 2.23 |
| Exact authorized full-text search | 1.136042 ms | 0.491208 ms | 2.31 |
| One-hop graph traversal | 0.281917 ms | 0.245208 ms | 1.15 |
| KV: 80% reads / 20% durable puts | 0.066417 ms | 0.058417 ms | 1.14 |
| Durable mixed transaction | 7.813083 ms | 6.914375 ms | 1.13 |

These are small warm, sequential embedded development workloads: 256 products,
eight suppliers, 256 edges, three repeats, ten warmups and 100 measured operations
per profile/repeat. They do not measure TLS/connections, a large multi-hop graph,
single-table point SELECT latency, RSS/CPU, or a PostgreSQL baseline.

This shared checkout received concurrent system-catalog/read-only-host changes
between builds. The baseline source tree was not archived. These observations
compare development builds and cannot isolate each change's effect. Even the KV
path, which received no intentional lookup optimization, shifted by about 14%;
small changes, especially the graph/mixed deltas, should not be treated as a
reliable standalone speedup. Hardware/storage and scheduling variation remain
uncontrolled. The semantic oracles and candidate-count proof are independent of
wall-clock timing.

Raw CSV attempts and JSON summaries are retained under
[`evidence/query-optimization-2026-11-20/`](evidence/query-optimization-2026-11-20/).
The databases are synthetic and remain in the ignored target directories.
Gate logs and source manifests distinguish this run from historical evidence.

The final completed checkout passed all three required gates:

- `cargo fmt --all -- --check`.
- `cargo clippy --workspace --all-targets -- -D warnings`.
- `cargo test --workspace` with localhost access: **323 passed, zero failed,
  one ignored** full-size restore; all doctest targets passed. Both 1,000-cycle
  recovery matrices passed. Source manifests/lock and all Rust source hashes
  were identical at the start and end of this final test run.

Earlier attempts are retained, including sandbox-denied localhost binding and
a run with 319 successful runtime tests that stopped at the admin doctest while
concurrent Studio edits referenced a not-yet-present `studio/hosted.rs`.
Once that work landed, workspace formatting and one behavior-preserving revision
guard simplification cleared its strict Clippy warning. The complete suite was
then rerun, including the new hosted Studio tests. No tests were weakened or
removed. The full 10 GiB restore, native SSD qualification, CPU/RSS scaling and
direct PostgreSQL comparison remain unexecuted by this work. See the
[result summary](evidence/query-optimization-2026-11-20/summary.json) and retained logs.
