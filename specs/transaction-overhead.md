# Transaction overhead: shared read roots and incremental derived entries

This is the historical first transaction optimization. Its remaining write-map
copying limit is addressed by [the subsequent write-sharing implementation](write-sharing.md).
The measurements below remain the recorded results for that earlier change.

This development change removes whole-State copying from read transaction
setup, statement capture and savepoints. It does not establish PostgreSQL parity,
production capacity or a hard memory bound.

## Implementation

The previous begin path cloned State, including canonical-record and derived
access maps, metadata, receipts and audit history. Every statement captured
another State copy; savepoint creation and rollback-to also copied it. Row
payloads used Arc already, but all their map structures were still copied.

`WorkingState` now holds an Arc to the same immutable State as the transaction
snapshot. Read-only operations and statement/savepoint captures clone that
reference. First mutable access uses `Arc::make_mut` to detach a private State.
Rollback restores the saved root, including its canonical/index combination.
Read/conflict footprints, mode flags, failure handling and provenance/control
retention keep their existing behavior. Ordinary writes still pass through
authorization, constraints, triggers and the same commit boundary.

Ordinary insert/put/delete and commit publication now remove the affected row's
old derived references and insert its new references. Ordered, JSON, text and
inbound/outbound adjacency entries use the same normalized key generation as the
full rebuild. Empty buckets disappear and shared buckets retain other records.
Publication patches the latest committed State after the existing conflict
checks, preserving unrelated committed changes. Metadata changes retain a full
rebuild; recovery and expiration retain their existing rebuild paths.

WAL synchronization still precedes durable success. Ambiguous storage still
stops writes. State/WAL/snapshot encodings and volatile-persistence filtering are
unchanged. The optimization introduces no runtime dependency or alternate record
model.

## Controlled comparison

The new Rust `transaction-benchmark` binary was built before changing the engine.
The baseline source archive, all source hashes and executable checksum were
retained. The benchmark source and Cargo manifests/lock are identical across the
two measured builds. The runtime code difference is confined to the core's
working-state ownership and derived-entry maintenance. A comparison example was
added separately; it is not compiled into either benchmark executable.

Runs executed in **baseline → optimized → optimized → baseline** order, without
running compilers/tests concurrently with the benchmarks. Each run used:

- Fresh encrypted durable fixtures at 64, 256 and 1,024 documents, with eight
  suppliers and one edge per document; ordered and text indexes.
- Three repeats per fixture size, ten warmups and 100 measured operations per
  profile/repeat, seed 20261120. Ten profiles produce 9,000 attempts per run.
- A non-admin tenant-scoped session with explicit grants and serializable
  transactions. Durable puts include normal synchronization and index work.
- Read profiles first and durable puts last; a new fixture for each size/repeat.
- Timing from begin through rollback/commit. Result verification, result
  destruction, fixture construction and CSV output are outside operation timing.

All **36,000 measured attempts** across the four runs succeeded. Query results
passed generated row/BM25/graph oracles; durable puts required durable receipts,
and each fixture passed its final integrity check. Comparison pools two
runs per build, giving 600 samples per build for each size/profile. Percentiles
use nearest rank over raw operation attempts. A Rust comparison tool rejects
failed, duplicate, incomplete or mismatched run/sample matrices.

## Results

At **1,024 documents + 1,024 edges + eight suppliers**, pooled latency was:

| Operation | Before p50 | After p50 | Before / after | Before p95 | After p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Begin + rollback only | 185.375 µs | 0.125 µs | 1,483× | 242.667 µs | 0.167 µs |
| Native point read transaction | 188.375 µs | 1.375 µs | 137× | 253.334 µs | 1.709 µs |
| SQL point SELECT transaction | 395.417 µs | 13.458 µs | 29.38× | 565.833 µs | 15.083 µs |
| Eight SQL SELECTs in one transaction | 1,822.792 µs | 107.209 µs | 17.00× | 1,966.083 µs | 114.917 µs |
| Eight native reads with savepoint/rollback-to | 3,333.500 µs | 9.333 µs | 357.17× | 3,880.958 µs | 9.833 µs |
| SQL COUNT scan | 1,491.459 µs | 1,062.458 µs | 1.40× | 1,767.417 µs | 1,105.500 µs |
| SQL join + key predicate | 2,067.333 µs | 1,577.584 µs | 1.31× | 2,558.417 µs | 1,691.708 µs |
| Exact full-text search, top 20 | 1,599.041 µs | 1,309.666 µs | 1.22× | 1,940.041 µs | 1,500.500 µs |
| One-hop graph traversal | 834.416 µs | 608.709 µs | 1.37× | 970.333 µs | 664.000 µs |
| One-record durable put transaction | 7,243.625 µs | 4,176.833 µs | 1.73× | 9,075.709 µs | 5,211.833 µs |

The large begin/savepoint ratios describe bookkeeping operations, not useful
queries or concurrent throughput. Optimized begin is near the timer/driver floor,
so its precise ratio should not be generalized. End-to-end SQL point latency shows the removed
copying cost more usefully. Scans, joins, ranking and graph queries still do their
ordinary row work, so their improvement is smaller.

| Documents (plus the same number of edges) | SQL point p50 before | SQL point p50 after | Before / after |
| --- | ---: | ---: | ---: |
| 64 | 54.750 µs | 23.250 µs | 2.35× |
| 256 | 114.084 µs | 15.667 µs | 7.28× |
| 1,024 | 395.417 µs | 13.458 µs | 29.38× |

Post-change absolute times vary with host/cache/clock conditions; this table is
not evidence that larger databases make queries faster. Read-root sharing is
independent of record count, while the removed map-copying cost grew with it.

## Reproduce

Build the same benchmark from the retained baseline source archive and the
optimized source using the recorded Rust toolchain, with release overflow checks
enabled. Keep a separate executable for each build, then run each twice in the
order above, using a fresh output directory for every invocation:

```sh
cargo build --release --locked -p db-sim --bin transaction-benchmark
target/release/transaction-benchmark \
  --output /path/to/fresh/output --rows 64,256,1024 \
  --iterations 100 --repeats 3 --warmup 10 --seed 20261120

cargo run --release --locked -p db-sim --example compare_transactions -- \
  /path/to/fresh/comparison.json BEFORE_ONE BEFORE_TWO AFTER_ONE AFTER_TWO
```

CSV attempts, per-run summaries, pooled comparisons, source archives/manifests,
binary hashes and validation evidence are retained in
[`evidence/transaction-overhead-2026-11-20/`](evidence/transaction-overhead-2026-11-20/).
The synthetic databases and executable copies remain in the ignored
`target/transaction-overhead-20261120/` directory. The fixture encryption key is
public synthetic test data and must never protect real data.

## Verification and remaining limits

Four new core invariants prove shared read/savepoint identity; copy-on-write
detachment; exact root restoration after failed constraints/rollback; old
snapshot isolation; index equality against a full reconstruction; shared posting
and tenant separation; graph endpoint changes; and merging disjoint commits into
the current root. Existing SQL/point/BM25/BFS regressions pass. The two Rust
benchmark/comparison checks verify independent result expectations, exact
percentile rules and rejection of missing/duplicate samples.

This is a warm, sequential embedded development comparison on a shared macOS
ARM64 host with an unverified storage device. CPU time, allocation/RSS, cold-cache
behavior, connection/TLS overhead and concurrent throughput were not measured.
There is no PostgreSQL baseline or statistical-significance claim.

Writers still copy State maps at mutable detachment and commit, and nested write
statements can require further copies. Commit still scans records for admission
accounting and retains receipt/audit housekeeping and its synchronization mutex.
The derived-entry patch reduces reconstruction work; it does not turn write
transactions into O(changed-records) persistent-map operations. A proper write
delta/persistent-map design is the next step if these costs dominate measured
workloads. Snapshot and disk-scale storage qualification remain separate work.

Final formatting and strict workspace/all-target Clippy passed. The complete
workspace test run passed **331 tests, zero failed, three ignored**, including
all doctest targets and both 1,000-cycle opaque/full-core recovery matrices.
Source/manifests/lock hashes were unchanged across validation. The ignored checks
are the Docker image integration fixture, opt-in hosted Bun HTTP fixture and
qualifying-host Linux 10 GiB restore. None is claimed as passed. Detailed results
are in the [evidence summary](evidence/transaction-overhead-2026-11-20/summary.json).
