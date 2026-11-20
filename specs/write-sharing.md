# Write-side sharing: bounded path copies instead of whole data maps

Ordinary record writes, statement/savepoint detachment and commit publication
now share unchanged collection nodes. This follows the earlier shared read-root
optimization and specifically addresses its remaining whole-map copying cost.

## Implementation and invariants

The core uses pinned `imbl` 7.0.2 persistent ordered maps for canonical records,
derived access entries, table versions and receipts. Each posting bucket is a
persistent ordered set, including high-frequency text terms and graph adjacency.
Audit history is a shared persistent vector. See the library's
[ordered-map documentation](https://docs.rs/imbl/latest/imbl/type.OrdMap.html)
for its node sharing and path-copying operations. One direct dependency and eight
new transitive packages were added to the lockfile; no external runtime was added.

State copies clone collection roots. A small update copies affected tree paths,
not every row/reference/receipt. Metadata stays in transparent shared containers;
ordinary data writes do not clone tables, schemas, grants, routines or types.
Explicit schema/policy edits may detach and copy their own metadata container.
Schema migrations retain their bounded bulk staging/rebuild path.

The existing mutation pipeline still performs authorization, policy checks,
constraints, triggers, derived-entry normalization and provenance checks. Failed
statements/savepoints restore the earlier combined canonical/index root. A
commit patches the latest validated root, preserving disjoint commits and old
snapshots. Collection conflict fences and request receipt semantics are unchanged.
Durable success still follows WAL synchronization; uncertain I/O still stops writes.

Retention scans borrow entries and remove only expired keys/positions, avoiding a
whole collection reconstruction when nothing expires. Audit removal preserves
order even when timestamps are nonmonotonic. The bounded expiry bitmap remains
the existing portable Vec format; encoding its contents is unchanged.

New tests count value clones on 4,096-entry maps, posting sets and audit vectors:
root cloning copies zero values, and a single update/append copies fewer than
512 values. They also prove metadata/unaffected-posting identity sharing and
compare incremental indexes with full reconstruction. Existing snapshot,
rollback, disjoint-commit, constraints, authorization and provenance checks remain.

## Format compatibility

Persistent nodes are never persisted as implementation-specific node layouts.
Serde writes the same ordered logical maps and arrays as the former BTree/Vec
containers. Shared metadata is transparent; schema decoding still uses the
existing schema-registry decoder. WAL/snapshot versions and row encodings did
not change. Byte-level tests compare logical collection encodings.

An independent executable probe was built against the baseline and optimized
cores. Its eight successful steps were:

1. Baseline creates/checkpoints a fresh durable indexed fixture, after adding a
   volatile canary through a separate memory-only transaction.
2. Optimized core verifies the baseline checkpoint and canary exclusion.
3. Optimized core commits an indexed update without a checkpoint.
4. Baseline replays and verifies that new WAL update.
5. Baseline commits a second update without a checkpoint.
6. Optimized core replays and verifies both updates.
7. Optimized core writes a checkpoint.
8. Baseline reopens and verifies the new checkpoint.

The probe checks exact canonical rows, decimals, reserved JSON object keys,
registered schemas, durable receipts, non-admin grants, ordered/JSON/text indexes,
graph relations and absence of volatile payloads after reopen. This is local
format/semantic evidence, not physical power-loss or Linux storage qualification.

## Controlled benchmark

The Rust transaction benchmark now includes a staged indexed put/read/rollback,
one durable put, and eight indexed puts in one durable transaction. Every
committed value is read back and checked outside timing. Query profiles remain
begin, native/SQL point reads, eight SELECTs, savepoints, count, join, text and
graph. Schema, indexes, security, isolation and durability match across builds.

During development the checkout was renamed from db-kernel to db-core. The
archived baseline was normalized to the same crate/import naming, and current
unrelated source changes (including the saved routine-language compatibility
alias) were copied into it. The old transaction implementation was retained in
its five affected core files. Benchmark source is byte-identical across the two
timed builds. The separate initial pre-rename exploratory run is excluded.

Final order was **baseline-core-a1 → optimized-b1 → optimized-b2 → baseline-core-a2**.
Each run used fresh fixtures with 64, 256 and 1,024 documents, the same number of
edges, eight suppliers, three repeats, ten warmups and 100 measured operations
per profile/repeat, seed 20261120. Twelve profiles yield 10,800 attempts per run.
All **43,200 measured attempts succeeded**, with generated query/own-write/committed
value oracles and final integrity checks. Each size/profile/build has 600 samples.
The Rust comparison tool validates complete successful matrices and pools raw
samples using nearest-rank percentiles. Test/compiler jobs from this task did
not overlap the final benchmark runs.

## Results at 1,024 documents plus 1,024 edges

All times are pooled operation latency, including transaction begin and
rollback/commit. Result verification, result destruction, fixture setup and CSV
output are excluded. Staging includes an own-value read and rollback, so it does
not synchronize a durable log. Eight-write latency is for the complete transaction.

| Operation | Before p50 | After p50 | Before / after | Before p95 | After p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Staged indexed put + read + rollback | 203.417 µs | 21.833 µs | 9.32× | 526.584 µs | 25.208 µs |
| One durable indexed put | 4,069.542 µs | 3,962.125 µs | 1.03× | 6,068.666 µs | 4,295.459 µs |
| Eight durable indexed puts | 6,019.459 µs | 4,820.791 µs | 1.25× | 7,078.500 µs | 5,858.625 µs |
| SQL point SELECT | 13.458 µs | 13.167 µs | 1.02× | 14.667 µs | 15.334 µs |
| Eight SQL SELECTs | 111.125 µs | 104.250 µs | 1.07× | 120.750 µs | 112.459 µs |
| COUNT scan | 1,095.625 µs | 1,044.375 µs | 1.05× | 1,203.667 µs | 1,079.000 µs |
| SQL join | 1,609.625 µs | 1,572.375 µs | 1.02× | 1,713.125 µs | 1,714.917 µs |
| Full-text search | 1,348.209 µs | 1,303.542 µs | 1.03× | 1,851.000 µs | 1,417.750 µs |
| One-hop graph | 617.667 µs | 605.125 µs | 1.02× | 729.250 µs | 666.917 µs |

The write-staging improvement grows with database size:

| Documents (plus matching edge count) | Staged put before | Staged put after | Before / after |
| --- | ---: | ---: | ---: |
| 64 | 24.084 µs | 12.833 µs | 1.88× |
| 256 | 57.416 µs | 14.333 µs | 4.01× |
| 1,024 | 203.417 µs | 21.833 µs | 9.32× |

This removes size-dependent copying. It does not make the complete write O(log N):
constraints, admission, expiry and retention still scan. A durable single put is
still dominated by synchronization and changed little in these runs. Eight-write
transaction median latency fell about 20%. Read-only medians shifted only 2–7%,
and some query p95 values rose; treat query performance as broadly unchanged.
The small shifts are not evidence of a dependable general query speedup.

## Reproduce and inspect

Build `transaction-benchmark` from each retained source archive with the recorded
toolchain and lockfile, keeping separate executable copies. Run each twice in
the stated order with fresh output paths:

```sh
cargo build --release --locked -p db-sim --bin transaction-benchmark
target/release/transaction-benchmark --output /fresh/output \
  --rows 64,256,1024 --iterations 100 --repeats 3 --warmup 10 --seed 20261120
cargo run --release --locked -p db-sim --example compare_transactions -- \
  /fresh/comparison.json BEFORE_ONE BEFORE_TWO AFTER_ONE AFTER_TWO
```

Use `write_format_probe create|verify|update|checkpoint DIRECTORY REVISION` from
the two builds for the eight-step compatibility sequence. Source archives,
manifests, executable checksums, raw CSV/JSON and the pooled comparison are under
[`evidence/write-sharing-2026-11-20/`](evidence/write-sharing-2026-11-20/).
Synthetic databases and executable copies remain in the ignored target directory.

## Limits and validation

This is a warm sequential embedded comparison on a shared macOS ARM64 development
host with an unverified storage device. CPU time, actual allocated bytes/RSS,
network/TLS, concurrent throughput, cold-cache behavior and PostgreSQL comparisons
were not measured. Copy counters prove bounded value cloning, not a process-RSS
ceiling. Root sharing can retain old nodes until their snapshots/savepoints end.

Explicit metadata/schema edits, schema rebuilds and checkpoints still perform
bulk work. Constraint/admission/expiry/receipt/audit scans and the commit mutex
remain. Existing conservative conflict fences were not relaxed. A dependency
audit, full Linux/SSD qualification and the opt-in 10 GiB restore are not claimed.
Statement/savepoint capture still copies delta-sized write-tracking sets; the
database-sized maps now share their roots and unchanged paths.

Final formatting and strict all-target workspace Clippy passed. The complete
workspace suite passed **336 tests, zero failed, three ignored**, including all
doctest targets and both 1,000-cycle opaque/full-core recovery matrices. Source,
manifest and lock hashes were unchanged across validation. The ignored Docker
image, hosted HTTP and Linux 10 GiB fixtures are not claimed as passed. See the
[evidence summary](evidence/write-sharing-2026-11-20/summary.json).
