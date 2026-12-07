# Reproducible synthetic workload evidence

The `benchmark` binary exercises the real core and SQL adapter against fresh
encrypted durable databases. It does not establish a production SLO or compare
this project against another database.

```sh
cargo run --release -p db-sim --bin benchmark -- \
  --output /path/to/new/evidence-directory \
  --iterations 100 --repeats 3 --rows 64 --warmup 10 --seed 1 \
  --hardware-label "Linux x86_64 local SSD model and filesystem"
```

The output directory must not exist. Existing data is never opened or replaced.
Each profile/repeat builds an independent fixture with eight suppliers, the
requested number of products and edges, a JSON scalar index, a text index, and
an outbox. The encryption key is a known synthetic fixture key. Workloads use a
non-admin tenant-scoped session with explicit grants. Transport is in-process;
TLS overhead is not measured.

| Profile | Measured operation |
| --- | --- |
| KV | 80% point reads and 20% durable puts, including all index maintenance |
| SQL | Supplier join plus primary-key and typed JSON predicates |
| Search | Exact authorized BM25 for `cotton OR polyester`, limit 20 |
| Graph | One-hop supplier-to-products traversal |
| Mixed | One durable product/edge/outbox update with JSON index, search and graph reads in the same transaction |

All operation samples cover begin through commit or rollback. The fixture and
warmup phases are excluded from per-operation samples. Each repeat restarts
the seeded key stream against a fresh fixture. Warmup remains explicit in the
summary. Read-only profiles do not claim to measure an fsync per query.

`latencies.csv` records every measured attempt, profile, repeat, iteration,
latency in nanoseconds, and outcome. `summary.json` records nearest-rank
p50/p95/p99, successful and attempted throughput, errors, retained WAL/data
bytes, fixture seed, limits, durability/isolation/security/transport, OS,
architecture, CPU where detectable, toolchain, build profile, and the supplied
hardware description. Throughput wall time includes CSV recording and driver
overhead. Retained file sizes are not physical write amplification.

Use `--profile kv`, `sql`, `search`, `graph`, or `mixed` for an isolated profile.
The binary requires at least three repeats. Larger fixtures, concurrency,
cold-cache behavior, maintenance interference, allocation/RSS measurement, and
device write amplification need separate measured work before production
claims.

## Executed development smoke run

The recorded smoke command used debug mode, 16 products, 10 measured operations
per profile/repeat, two warmup operations, seed 19, and three repeats of all five
profiles. It completed 15 runs and 150 measured operations with zero errors.
The host was macOS; its storage device was unverified. These small debug samples
validate the measurement path and are not performance estimates.

Raw evidence is checked in under `evidence/benchmark-development/` as
`latencies.csv`, `summary.json`, and `SHA256SUMS`. The generated databases remain
outside the repository evidence directory.

## Executed release development run

The 20 November 2026 local continuation also ran the release benchmark with
64 products, seed 20261120, 10 warmups, and 100 measured operations for each
of three repeats across all five profiles. All 1,500 operations succeeded.
Raw samples and summary are retained under
`evidence/local-development-2026-11-20/benchmark/`. This shared macOS ARM64
development-host run used an unverified storage device and establishes no
native Linux performance or production SLO.

## 10 GiB restore validation

The ignored `large_fixture::linux_reference_10gib_snapshot_restore` test keeps
the full target fixed: 10,240 durable rows with 1 MiB of actual text per row,
exactly 10 GiB of logical payload. A row-specific seeded generator replaces the
old repeated `x` payload, so swapped rows and changed bytes are detectable.
Small-test settings cannot resize or reclassify this reference profile.

The full profile requires Linux x86_64, a release build, a nominal 64 GiB RAM
host, at least **60 GiB OS/cgroup-visible capacity**, **44 GiB available RAM**,
and **60 GiB free work-disk space**. The 4 GiB capacity margin accounts for
kernel-reserved memory: Linux documents `MemTotal` as usable RAM after reserved
memory and kernel code. Available memory is a separate estimate of headroom.
See the [Linux proc documentation](https://www.kernel.org/doc/html/latest/filesystems/proc.html#meminfo).

Preflight records `/proc/meminfo`, effective cgroup v1/v2 limits and current
usage, and `df -Pk` output. Capacity and available headroom are clamped to all
visible cgroup constraints. A large host total cannot bypass a smaller
container limit. The storage label is operator-supplied context; it does not
prove SSD hardware, device flush semantics, or an independent failure domain.

```sh
UDB_10GIB_ROOT=/path/to/existing/local-ssd-directory \
UDB_10GIB_RESULT_FILE=/path/to/fresh/evidence/large-fixture.json \
UDB_10GIB_STORAGE_LABEL="device and filesystem description" \
  cargo test --release -p db-sim --lib \
  large_fixture::linux_reference_10gib_snapshot_restore \
  -- --ignored --exact --nocapture --test-threads=1
```

`ROOT` and the result file's parent directory must already exist. The result
file must be fresh; previous evidence is never overwritten. Each run creates
new source, backup-archive, and isolated-restore directories under `ROOT`.
Full runs preserve those directories on success and failure, so account for
the retained disk use when planning another run.

Set `UDB_10GIB_PREFLIGHT_ONLY=1` with the same command to run identical platform
and resource checks without allocating database payloads. All measured
blockers are recorded together. A successful preflight reports
`status="preflight_passed"`; only a completed load/restore/verification reports
`status="passed"`. Preflight success alone never passes the 10 GiB gate.

### Verification and retained evidence

- Hash every expected record before insertion, then verify every restored byte,
  record SHA-256, ordered aggregate digest, canonical row count and logical byte
  count. The independent verifier does not reuse the storage codec's checksums.
- Populate a memory-only collection before backup. Verify its schema survives
  and all four volatile rows disappear from the restored database.
- Hash the backup's files, copy them into a distinct restore directory, verify
  copied lengths and SHA-256 values, then open that copy. Check that the original
  archive remains unchanged after verification.
- Use fresh verification transactions for each bounded group. A complete
  10 GiB byte comparison can exceed the ordinary 60-second transaction lease.
- Persist phase progress, counts, timing, and process RSS/peak-RSS samples.
  Linux `VmHWM` is process-wide; it is not a per-operation allocation measure.

The JSON result includes the data/work directory and compact evidence
directory. With an explicit result file, `progress.jsonl`,
`expected-records.tsv`, and `backup-inventory.json` live in a unique sibling
`fixture-artifacts-*` directory, so validation automation can archive evidence
without uploading the large database trees. Reports are updated atomically at
each phase. Unexpected errors and panics mark the run failed and retain prior
progress. A process kill can leave the last recorded phase as `running`; it
must not be interpreted as success.

### Small companion validation

`large_fixture::restore_fixture_small` exercises the same loading, backup copy,
restore, byte/digest verification and volatile-exclusion machinery. Defaults
are 32 rows of 4,096 bytes, not a reference-profile substitute.

```sh
UDB_SMALL_FIXTURE_ROOT=/path/to/existing/work-directory \
UDB_SMALL_FIXTURE_RESULT_FILE=/path/to/fresh/evidence/small-fixture.json \
UDB_SMALL_FIXTURE_ROWS=1024 \
UDB_SMALL_FIXTURE_PAYLOAD_BYTES=262144 \
  cargo test --release -p db-sim --lib \
  large_fixture::restore_fixture_small -- --exact --nocapture --test-threads=1
```

This example is a separately labeled 256 MiB scaled run. Configurable small
settings are `ROWS`, `PAYLOAD_BYTES`, `CHUNK_ROWS`, `VERIFY_CHUNK_ROWS` and `SEED`,
all prefixed `UDB_SMALL_FIXTURE_`. Small targets are bounded to 1 GiB total,
chunks to 1–32 rows, and per-row payload to 64–1,048,576 bytes. Their preflight
budgets scale with the requested data; they do not waive the full profile's
requirements. On sandboxed macOS, if physical-memory `sysctl` is denied, a small
run may use available pages as an explicitly labeled conservative capacity
lower bound. Full Linux validation never uses that fallback.

Small runs with an explicit result file preserve data and compact evidence.
Ordinary default test runs clean their temporary files. The lease regression
deliberately pauses between three verification groups for longer than a single
configured lease; it proves that each group gets a new transaction.

The full 10 GiB run still needs execution on a qualifying Linux x86_64 host.
Neither a small companion pass nor resource preflight certifies complete A11,
physical power-loss durability, RPO/RTO targets, or all-model restore coverage.

## Scale probe (2026-11-23)

`crates/db-sim/examples/scale_probe.rs` measures how per-operation cost moves with
database size: embedded API, one thread, warm, release build, macOS ARM64, non-admin
tenant session, no network or TLS. Loads commit 1,000 rows per transaction. Raw output is
in [scale-probe-2026-11-23](evidence/scale-probe-2026-11-23/). One run per size; this is
development evidence, not a PostgreSQL or Redis comparison and not a performance promise.

```sh
cargo run --release --locked -p db-sim --example scale_probe -- 1000,10000,100000
```

"Before" is the tree prior to the changes below; it was not run at 100,000 rows because a
1,000-row transaction into a table with an alternate key then exceeds the work limit.

| Operation (median) | Before, 1k rows | Before, 10k | After, 1k | After, 10k | After, 100k |
|---|---|---|---|---|---|
| Load, plain table (rows/s) | 27,182 | 27,535 | 49,797 | 47,867 | 45,413 |
| Load, table with UNIQUE (rows/s) | 4,796 | 421 | 47,328 | 43,873 | 41,356 |
| Load, memory-only table (rows/s) | 39,596 | 34,704 | 93,285 | 84,801 | 77,739 |
| Memory-only put + commit | 218 µs | 2,518 µs | 19 µs | 22 µs | 26 µs |
| Memory-only get | 1.7 µs | 2.4 µs | 1.7 µs | 2.1 µs | 3.0 µs |
| Durable put + commit | 4.1 ms | 7.1 ms | 3.9 ms | 3.9 ms | 3.9 ms |
| SQL primary-key select | 19 µs | 20 µs | 19 µs | 19 µs | 20 µs |
| SQL `IN` list of 10 keys | 3.6 ms | 37.4 ms | 63 µs | 67 µs | 73 µs |
| SQL join, first table by key | 2.1 ms | 21.6 ms | 33 µs | 35 µs | 37 µs |
| SQL `ORDER BY id LIMIT 10` | 2.0 ms | 23.3 ms | 22 µs | 22 µs | 22 µs |
| SQL filter scan of a 100-row table | 152 µs | 343 µs | 86 µs | 87 µs | 90 µs |

What changed: table scans and constraint passes read one table's key range instead of
filtering every record; a write probes its own alternate keys, references and edge endpoints
instead of revalidating the table; the admission estimate, expiry deadlines and per-table
row counts are running totals; receipt retention runs when the earliest receipt falls due;
savepoints share the write set; row policy is resolved once per table per statement; clock
reads are batched; checkpoints wait for the log to grow as large as the data; `IN` lists,
first-table join predicates and unfiltered `LIMIT` use lookups.

Still open: a durable commit is one synchronous `F_FULLFSYNC` (about 3.9 ms here) with no
group commit; a checkpoint rewrites all durable rows under the commit lock; rows are copied
several times per read; statements are re-parsed; graph traversal reads the whole edge
table; nothing here was measured through the server, under concurrency, or against
PostgreSQL or Redis on the same host.

### Same-host reference: PostgreSQL and Redis (2026-11-23)

`crates/db-client/examples/server_probe.rs` runs the workload through the ordinary server:
release build, native macOS, one mutual-TLS loopback connection, one request at a time, an
administrative identity, 100,000 rows in `plain` and 20,000 in the other tables. PostgreSQL
17.10 and Redis 7 ran the same statements from stock container images in the Docker Desktop
Linux VM with default settings, driven by `pgbench -c 1 -M prepared` over a unix socket and
`redis-benchmark -c 1` over loopback. Raw output:
[server-probe.json](evidence/scale-probe-2026-11-23/server-probe.json),
[postgres-redis-reference.txt](evidence/scale-probe-2026-11-23/postgres-redis-reference.txt).

| Operation | Unified DB | PostgreSQL | Redis |
|---|---|---|---|
| Load, 1,000 single-row inserts per transaction (rows/s) | 23,708 | 34,281 | |
| Load, table with UNIQUE (rows/s) | 23,608 | 29,988 | |
| Load, table with a foreign key (rows/s) | 25,675 | 31,076 | |
| Load, memory-only / UNLOGGED table (rows/s) | 29,484 | 35,509 | |
| Memory-only put, one per request | 46 µs | 36 µs (UNLOGGED upsert) | 25 µs (SET) |
| Memory-only get | 28 µs | 32 µs (UNLOGGED select) | 24 µs (GET) |
| Select by primary key | 40 µs | 32 µs | |
| Select 10 rows by index | 51 µs | 33 µs | |
| Select `IN` list of 10 keys | 80 µs | 37 µs | |
| Join, first table by key | 45 µs | 39 µs | |
| `ORDER BY id LIMIT 10` | 49 µs | 34 µs | |
| Durable single-row update, autocommit | 4,062 µs | 101 µs (not comparable) | |

Read this narrowly. It is one run, one connection and no concurrency; Unified DB serializes
commits behind one lock and was not measured with parallel clients. The systems did not run
on the same kernel or transport: Unified DB ran natively with TLS, the others inside a VM
without it. The durable row is not a like-for-like result: Unified DB waits for
`F_FULLFSYNC` on the host disk, while `fdatasync` inside the VM does not force the physical
device, so that PostgreSQL figure does not measure the same guarantee. One request carrying
1,000 inserts (`atomic_batch`) loaded 70,265 rows/s; PostgreSQL's 1,181,474 rows/s for one
`INSERT ... SELECT generate_series` statement generates its rows inside the server and is
not the equivalent of shipping 1,000 rows. No native PostgreSQL or Redis was available on
this host, so nothing here supports a durability or capacity comparison.

### Same VM, same limits (2026-11-23)

The earlier reference ran Unified DB natively and the others in a VM. This run puts all
three in the same Docker Desktop Linux VM, each alone in a container limited to 2 CPUs and
6 GiB, default configuration, client in the same container, one connection. Unified DB is
the static musl build from this tree with mutual TLS over loopback. Raw output:
[same-vm-unified.json](evidence/scale-probe-2026-11-23/same-vm-unified.json),
[same-vm-postgres-redis.txt](evidence/scale-probe-2026-11-23/same-vm-postgres-redis.txt).

| Operation | Unified DB | PostgreSQL 17 | Redis 7 |
|---|---|---|---|
| Load, 1,000 single-row inserts per transaction (rows/s) | 14,584 | 16,140 | |
| Load, table with UNIQUE (rows/s) | 14,783 | 19,707 | |
| Load, table with a foreign key (rows/s) | 15,955 | 23,423 | |
| Load, memory-only / UNLOGGED table (rows/s) | 17,684 | 34,084 | |
| Memory-only put, one per request | 70 µs | 37 µs | 25 µs |
| Memory-only get | 36 µs | 30 µs | 24 µs |
| Select by primary key | 64 µs | 33 µs | |
| Select 10 rows by index | 90 µs | 33 µs | |
| Select `IN` list of 10 keys | 135 µs | 37 µs | |
| Join, first table by key | 93 µs | 39 µs | |
| `ORDER BY id LIMIT 10` | 68 µs | 33 µs | |
| Durable single-row update, autocommit | 587 µs | 118 µs | |

One run, one connection, no concurrency. Unified DB is 1.1–2.3 times slower on loads,
1.2–3.6 times slower on reads and 5 times slower on a durable single-row update. A round
trip to Redis in this VM costs about 24 µs, so that is the floor any request-per-operation
figure here can approach. The separate benchmark lab's smoke profile passed against this
tree but is too small (262 KB) to compare speeds; its 1 GiB profile was not run because the
Docker volume had 38.5 GB free of the 40 GB it requires.

### Per-request cost after the same-VM run (2026-11-23)

Profiling the server under one-request-at-a-time load showed the connection thread waiting
on the socket for about three quarters of a memory-only get: the round trip, not the engine,
bounds that figure. The engine-side costs that did show were removed:

- parsed statements are cached per thread by exact SQL text (names, types, grants and
  parameters are still resolved on every execution);
- row revisions draw operating-system entropy 64 at a time instead of one system call per row;
- a log record leaves in one write and is synced with `sync_data`;
- static musl builds of `db-server`, `db-admin` and `unified-db` use mimalloc. musl's
  allocator measured 93 ns per small allocation and release in the VM against 14 ns natively.

Embedded probe, native macOS, 10,000 rows, before → after these four changes: SQL
primary-key select 19 → 8.7 µs, index lookup of 10 rows 29 → 16 µs, join by key 35 → 15 µs,
`IN` list of 10 keys 67 → 38 µs, `ORDER BY id LIMIT 10` 22 → 10 µs, memory-only put and
commit 22 → 14 µs, load 48,000 → 68,000 rows/s, memory-only load 85,000 → 144,000 rows/s.

In the VM the host was busy with unrelated compilation (load average about 7), so only a
paired comparison under the same load is reported, two runs each, 2 CPUs: with musl's
allocator a memory-only get took 43 and 43 µs and a primary-key select 61 and 72 µs; with
mimalloc 34 and 41 µs and 41 and 39 µs. The full same-VM table above was not re-measured on
a quiet host and still describes the tree before these changes.

Not done: a durable commit in the VM is dominated by syncing a log file that grows on every
append. A probe measured 535 µs for append plus `fdatasync` against 156–178 µs for writing
into a preallocated file. Preallocating the log changes how recovery tells a zero-filled
tail and a torn final record from corruption, so it needs its own design and crash tests.
Every memory-only commit also still writes an audit event, and the default limit of 100,000
retained events stops a key-value workload after 100,000 commits in a day.

### Preallocated log (2026-11-23)

The log file is now zero-filled ahead of its records in extents of 1 MiB doubling to
16 MiB, and a record is written at a tracked offset, so a commit's `sync_data` no longer
carries a change of file length. Recovery reads a log as ending where only zeros follow.
The one record that may have been written without being synced is dropped when a frame of
it fails and that frame has a whole 512-byte aligned sector of zeros or an all-zero
authentication tag; a frame that fails without such a gap, or any authentic frame of a
later record after a gap, refuses to open as corruption. A sector lost from the last
acknowledged record cannot be told from an unsynced write and is dropped with it; the
previous format had the equivalent blind spot when a final append and its length update
were both lost. New binaries read logs written before this change; older binaries reject
preallocated logs.

Same VM, 2 CPUs and 6 GiB, through the server, three alternating paired runs while the host
was busy with unrelated work (load average 5 to 13), durable single-row update, mean µs:

| Run | Before | Preallocated |
|---|---|---|
| 1 | 632 | 271 |
| 2 | 591 | 172 |
| 3 | 1,331 | 192 |

PostgreSQL measured 118 µs for the same statement earlier on a quieter host, so the two are
not yet compared under equal load. Other rows of the probe did not move beyond run-to-run
noise. Raw output: `same-vm-before-preallocation-*.json` and
`same-vm-preallocated-log-*.json` in
[scale-probe-2026-11-23](evidence/scale-probe-2026-11-23/).

Tested: every missing sector and sector-aligned cut of a final record, an out-of-order
pair of missing sectors, sampled single-bit changes in a middle and a final record, every
missing sector that precedes a later record, a replayed record in the padding, unpadded
logs from before the change, extent growth, and the existing fault points and
crash/reopen cycles. Not tested: a full disk during extension, and a crash between
extension and the first write into it, which have no fault hook yet.

### Same VM, same limits, after all changes (2026-11-23)

Repeat of the same-VM comparison on commit `7cd327d`: each engine alone in a container with
2 CPUs and 6 GiB, client in the same container, one connection, two interleaved rounds
(Unified DB, PostgreSQL, Redis, then again). Host load average was 4.4 to 5.1 on 18 cores
from unrelated desktop processes. Figures are the mean of the two rounds; both rounds are in
`same-vm-final-*` under [scale-probe-2026-11-23](evidence/scale-probe-2026-11-23/).

| Operation | Unified DB | PostgreSQL 17 | Redis 7 | Unified DB earlier |
|---|---|---|---|---|
| Load, 1,000 single-row inserts per transaction (rows/s) | 22,086 | 37,377 | | 14,584 |
| Load, table with UNIQUE (rows/s) | 20,650 | 35,356 | | 14,783 |
| Load, table with a foreign key (rows/s) | 21,758 | 27,360 | | 15,955 |
| Load, memory-only / UNLOGGED table (rows/s) | 24,155 | 37,982 | | 17,684 |
| Load, one request per 1,000 rows (rows/s) | 76,013 | | | 53,645 |
| Memory-only put, one per request | 58 µs | 34 µs | 27 µs | 70 µs |
| Memory-only get | 35 µs | 28 µs | 26 µs | 36 µs |
| Select by primary key | 37 µs | 31 µs | | 64 µs |
| Select 10 rows by index | 59 µs | 31 µs | | 90 µs |
| Select `IN` list of 10 keys | 88 µs | 35 µs | | 135 µs |
| Join, first table by key | 48 µs | 39 µs | | 93 µs |
| `ORDER BY id LIMIT 10` | 48 µs | 33 µs | | 68 µs |
| Durable single-row update, autocommit | 215 µs | 99 µs | | 587 µs |

"Earlier" is the first same-VM run above, before the statement cache, pooled entropy,
mimalloc and the preallocated log. PostgreSQL's load figures were also about twice as high
in this run as in that one, so load rows should be compared within a run, not across runs.
Unified DB is now 1.2 to 1.3 times slower than PostgreSQL on a primary-key select, a join by
key and a memory-only get, 1.5 to 1.9 times on loads, `LIMIT` and an index lookup, 2.2 times
on a durable update and 2.5 times on an `IN` list. A memory-only put costs 2.2 times a Redis
`SET`. Still one connection, no concurrency, two rounds, and a host that was not idle.

### `IN` lists and exact lookups (2026-11-23)

Changes: several primary keys are read by one core call that resolves the table, its key
fields and the policy once; the first table is no longer joined to an empty seed row; when
an exact lookup's key states the whole predicate the recheck is skipped; exact lookups
return only the columns the query names (a row policy or denied path still sees the whole
row); record keys are built without intermediate copies. The probe client also uses
mimalloc on musl, since its own parsing of a ten-row response was part of the earlier
figures while `pgbench` discards rows.

Same VM, 2 CPUs and 6 GiB, three interleaved rounds per configuration, host load average
3 to 7. Mean µs through the server; "before" is commit `8bac6e2` with the earlier client.

| Operation | Before | After | PostgreSQL 17, same rounds | After / PostgreSQL |
|---|---|---|---|---|
| Select `IN` list of 10 keys | 130 | 84 | 49 | 1.7 |
| Select 10 rows by index | 102 | 80 | 43 | 1.9 |
| Select by primary key | 55 | 51 | 40 | 1.3 |
| Join, first table by key | 60 | 55 | 51 | 1.1 |
| `ORDER BY id LIMIT 10` | 57 | 55 | 44 | 1.3 |
| Memory-only get | 50 | 45 | 40 | 1.1 |
| Memory-only put | 85 | 67 | 46 | 1.5 |
| Durable single-row update | 240 | 233 | 137 | 1.7 |
| Load, 1,000 inserts per transaction (rows/s) | 16,000 | 17,066 | 28,900 | 1.7 |

All engines were slower in these rounds than in the run on `7cd327d` above, PostgreSQL
included, so rows compare within this table only. The `IN` list went from 2.6 to 1.7 times
PostgreSQL. What remains is per returned row, not per key: the two ten-row queries cost
about 3 µs per row over a one-row select, against under 1 µs for PostgreSQL. A row is still
built as a name-keyed map, rebuilt with qualified names, projected into a third map, and
encoded as JSON twice on the server. Raw output: `in-list-*` in
[scale-probe-2026-11-23](evidence/scale-probe-2026-11-23/).

### Write path: shared map keys, receipts and audit events (2026-11-23)

Profiling a per-row write showed about 45% of its time in the persistent maps copying
`String` keys: a tree node holds dozens of them, and every statement's savepoint makes the
next write copy the path to its leaf. Changes:

- record and index-entry identities, search-statistic keys and receipt keys are `Arc<str>`;
  receipts and audit events are held behind `Arc`. A node copy now bumps reference counts.
  Persisted and wire forms are unchanged.
- per-table row counts are updated by borrowed name with no allocation; search statistics
  are kept only for tables that have a search index;
- a write checks permission on the row it replaces without building that row when no row
  policy or denied path has to read it; the constraint check no longer re-clones the table.

Embedded, native macOS, administrative session, memory-only table of 10,000 rows, mean µs
(host busy, load average 7 to 17, so compare within the table):

| Operation | Before | After |
|---|---|---|
| Put and commit, one row | 23.0 | 10.9 |
| Put, per row of a 1,000-row transaction | 10.2 | 6.3 |
| SQL insert, per row of a 1,000-row transaction | 11.4 | 7.7 |

Same VM, 2 CPUs and 6 GiB, through the server, three interleaved rounds, mean of rounds;
"before" is commit `f36895a`. The durable row uses rounds 2 and 3: in round 1 every engine,
PostgreSQL included, took over 2 ms per durable commit.

| Operation | Before | After | PostgreSQL 17 | Redis 7 | After / PostgreSQL |
|---|---|---|---|---|---|
| Load, 1,000 inserts per transaction (rows/s) | 20,815 | 23,861 | 37,700 | | 1.6 |
| Load, table with UNIQUE (rows/s) | 21,159 | 24,246 | 35,000 | | 1.4 |
| Load, table with a foreign key (rows/s) | 22,370 | 24,531 | 26,300 | | 1.1 |
| Load, memory-only / UNLOGGED (rows/s) | 25,670 | 26,278 | 37,000 | | 1.4 |
| Load, one request per 1,000 rows (rows/s, rounds 2 and 3) | 54,445 | 93,261 | | | |
| Memory-only put | 47 µs | 42 µs | 35 µs | 27 µs | 1.2 |
| Memory-only get | 33 µs | 31 µs | 29 µs | 27 µs | 1.1 |
| Select by primary key | 36 µs | 36 µs | 30 µs | | 1.2 |
| Select `IN` list of 10 keys | 57 µs | 57 µs | 34 µs | | 1.7 |
| Durable single-row update | 159 µs | 164 µs | 108 µs | | 1.5 |

Per-row loads are bound by one round trip per row: 42 µs for Unified DB against 27 µs for
PostgreSQL, which is what a Redis round trip costs in this VM. `pgbench` talks to PostgreSQL
over a unix socket without encryption; Unified DB's only listener is mutual TLS over TCP.
Part of each remaining per-request gap is that transport and not the engine, and this run
does not separate the two. Raw output: `write-path-*` in
[scale-probe-2026-11-23](evidence/scale-probe-2026-11-23/).

### Log extension faults and what bounds a durable update (2026-11-24)

Two storage fault points cover the log extension added with preallocation. `ExtensionFull`
stops the zero-fill partway as a full device would: the commit is refused as unavailable,
the writer is not poisoned, its offsets and sequence are unchanged, and a retry or a reopen
finds every acknowledged record. `AfterExtension` stops after the new extent is synced and
before the record is written: the caller sees an unknown outcome and the record is absent
after reopen. Both are exercised in the storage tests; the simulator's crash cycles write
records far smaller than an extent and do not reach them.

The durable single-row update was looked at again because it stayed at about 1.5 times
PostgreSQL. In the VM, writing 700 bytes into preallocated space and calling `fdatasync`
took 66 to 106 µs at the median, the same whether the write was unaligned, a block-aligned
8 KiB page, or a rewritten page as PostgreSQL does it, and the same on the container's
layered filesystem as on a volume. The sync is therefore about 70 µs for either engine and
is not the difference. Embedded and without any log, the same `UPDATE` on a memory-only
table costs about 1.8 times a native put and commit, spread across binding the statement,
resolving the table, the lookup, building the patched row, the per-statement path copy of
the persistent maps, the receipt and audit entries, and releasing the previous versions.
No single part exceeds a few percent of the request. Closing this gap, and the per-returned-
row gap on `IN` and index lookups, needs structural work rather than further trimming:
statement rollback that does not pin a snapshot of the maps, rows held by position instead
of by column name, and bound statements kept across executions.

Every commit adds an audit event and the default retains 100,000 for 24 hours, after which
commits are refused. That limit was left unchanged and is now stated in the README; the
embedded probe raises it for its own loops.
Superseded later on 2026-11-24: audit events moved to their own bounded log and no longer
refuse commits (README, "audit trail"). The probe no longer raises any audit limit.

### Search against Elasticsearch and Meilisearch (2026-11-24)

`crates/db-client/examples/search_probe.rs` loads the same 100,000 generated documents
(a four-word title, a thirty-word body, one of twenty categories, a price; 5,000-word
vocabulary with a long tail) into each engine and runs nine query shapes 300 times each,
asking for 20 hits. Same Docker VM, each engine alone in a container with 2 CPUs and 6 GiB,
client in the same container, one connection, one run. Elasticsearch 8.17.0 (2 GiB heap,
one shard, security off) and Meilisearch 1.12 ran with defaults over plain HTTP; Unified DB
ran its server with mutual TLS. Hosted Algolia was left out: it cannot run on this host.
Output: [compare.txt](evidence/search-probe-2026-11-24/compare.txt).

Load of 100,000 documents: Unified DB 13.5 s (durable, index maintained inside each
1,000-row transaction), Elasticsearch 3.3 s (bulk, then one refresh), Meilisearch 13.8 s
(asynchronous indexing, timed until the last task finished).

Median latency in µs, and agreement with Unified DB's answer for the same query:

| Query shape | Unified DB | Elasticsearch | Meilisearch | ES same total | ES shared top 10 |
|---|---|---|---|---|---|
| Common term (about 15,000 matches) | 44,463 | 981 | 438 | 100% | 59% |
| Rare term | 668 | 785 | 376 | 100% | 99% |
| Two terms, both required | 1,965 | 912 | 616 | 100% | 92% |
| Two terms, either | 26,114 | 1,047 | not supported | 100% | 55% |
| Prefix | 2,369 | 857 | 341 | 100% | 94% |
| One typo | 9,831 | 1,002 | 325 | 100% | 94% |
| Phrase | 6,399 | 1,026 | 313 | 100% | 61% |
| Term with a category filter | 6,080 | 976 | 389 | 100% | 35% |
| Term with category counts | 45,821 | 1,390 | 841 | 100% | 59% |

Unified DB and Elasticsearch reported the same total for every one of the 2,700 queries,
so the two agree on which documents match. Their first ten differ where many documents
score alike, as expected from different field weighting and tie order. Meilisearch ranks by
rules rather than BM25, reports estimated totals, and applies prefix and typo tolerance by
default rather than as operators, so its agreement columns are not meaningful and are left
out of the table.

Unified DB is at parity only when few documents match. Its latency grows with the number
of matches, about 3 µs each: it scores, orders and accounts for every match before keeping
twenty, where the other two stop early. That, not the transport, is the gap: 45 to 60
times slower than Elasticsearch on a common term and about 100 times slower than
Meilisearch.

### Search after keeping only the page (2026-11-24)

The structured search path scored, ordered and built a full row for every match before
keeping the page. Changes:

- a request ordered by score with no filter, facet, statistic, distinct column or cursor
  asks for the best `offset + limit` matches and takes the total from the match count;
- any other request keeps every match as a reference to its stored record, reads the
  columns it was already checked for from there, and builds rows for the page only (this
  path is taken only for a caller who sees every row unmodified);
- terms joined by AND and OR are answered exactly by posting-set algebra, so candidates are
  re-confirmed against the document only for a phrase or a negation;
- an exact word is found in a document by one lookup instead of comparing every word, and
  per-document scope names are no longer formatted;
- ties are ordered by the record identity instead of re-encoding each key;
- term facets tally text and integer values by borrowed value;
- the usage walk the server samples every second runs on a snapshot, not under the lock
  every request takes.

Same VM, 2 CPUs and 6 GiB, same 100,000 documents and 2,700 queries, median µs. Every query
returned the same total and the same first ten as before the change. Output:
[compare-after.txt](evidence/search-probe-2026-11-24/compare-after.txt).

| Query shape | Before | After | Elasticsearch | Meilisearch | After / Elasticsearch |
|---|---|---|---|---|---|
| Common term (about 16,000 matches) | 44,463 | 14,865 | 981 | 438 | 15 |
| Rare term | 668 | 376 | 785 | 376 | 0.5 |
| Two terms, both required | 1,965 | 1,409 | 912 | 616 | 1.5 |
| Two terms, either | 26,114 | 9,969 | 1,047 | not supported | 9.5 |
| Prefix | 2,369 | 1,184 | 857 | 341 | 1.4 |
| One typo | 9,831 | 6,125 | 1,002 | 325 | 6.1 |
| Phrase | 6,399 | 5,724 | 1,026 | 313 | 5.6 |
| Term with a category filter | 6,080 | 4,077 | 976 | 389 | 4.2 |
| Term with category counts | 45,821 | 23,771 | 1,390 | 841 | 17 |

Embedded and without the server, a term with 10,500 matches went from 7.0 to 3.3 ms and
the same term with category counts from 14.2 to 5.8 ms.

What remains is per match and structural. A posting holds record identities only, so each
match still costs a lookup of its record by a long text key and a read of that record's
term frequencies and field length before it can be scored: about 0.3 µs embedded and
about 0.9 µs in the VM. Elasticsearch and Meilisearch keep frequencies with the posting and
skip documents that cannot reach the page. Matching them on broad queries needs postings
that carry what scoring reads and an upper bound per block, which is a change to the index
structure rather than to this path. A typo-tolerant word still reads the field's whole
term dictionary.

### Search scored from the postings (2026-11-24)

Text postings now carry, for each record, how often the word occurs in the field, the
field's length in words, and the record itself. They replace the earlier record-identity
sets rather than sitting beside them. Queries of terms, prefixes, typo-tolerant words and
phrases joined by AND and OR are answered by merging these postings in record order:
each match is scored from the posting, the best page is kept in a bounded heap without
comparing identities (matches arrive in identity order, the tie order), and only the
returned hits are read. A phrase is confirmed against word positions on the record the
posting points to. Filters an ordered index answers narrow the merge through a hash set
instead of reading each match's row; term facets count values in a short list or an FNV
hash table. Negations still use the earlier path.

Same VM, 2 CPUs and 6 GiB, same 100,000 documents and 2,700 queries, median µs. Every query
returned the same total and the same first ten as the original implementation. Load is the
time to insert the 100,000 documents, durably, 1,000 per transaction.
Output: [compare-postings.txt](evidence/search-probe-2026-11-24/compare-postings.txt).

| Query shape | Original | Now | Elasticsearch | Meilisearch |
|---|---|---|---|---|
| Load (s) | 13.5 | 11.9 to 14.4 | 3.3 | 13.8 |
| Common term | 44,463 | 1,398 | 981 | 438 |
| Rare term | 668 | 185 | 785 | 376 |
| Two terms, both required | 1,965 | 1,463 | 912 | 616 |
| Two terms, either | 26,114 | 1,284 | 1,047 | not supported |
| Prefix | 2,369 | 227 | 857 | 341 |
| One typo | 9,831 | 1,381 | 1,002 | 325 |
| Phrase | 6,399 | 4,997 | 1,026 | 313 |
| Term with a category filter | 6,080 | 2,667 | 976 | 389 |
| Term with category counts | 45,821 | 5,741 | 1,390 | 841 |

Unified DB is now faster than both on rare terms and prefixes, within 1.2 to 1.6 times
Elasticsearch on broad terms, AND, OR and typos, and still behind on phrases, filters and
facets. Meilisearch is faster on everything but rare terms and prefixes.

What remains is structural. Records are identified by long text keys in persistent maps,
so merging compares strings and every touch of a record's row or a facet column is a
cache miss into the heap. The engines ahead of it use dense integer document numbers,
postings stored as compressed blocks with per-block score bounds that let a query skip
documents that cannot reach the page, positions inside the postings, and per-column
arrays for filtering and counting. Getting there means a new index layout, not further
work on this one.

### Search after facet codes (2026-11-26)

Term facets are now counted inside the merge from a small value code each record carries
per column ([facet-counts.md](facet-counts.md)). Same VM, 2 CPUs and 6 GiB per container,
same 100,000 documents and 2,700 queries, Unified DB at e349c25 with a 4 GiB memory
budget, two Unified DB runs, one each for Elasticsearch and Meilisearch, all on the same
day. Both Unified DB runs returned the same total and first ten as the reference for every
query. Other sessions shared the host, so single numbers are noisy: Elasticsearch ran about
20% slower than on 2026-11-25. Output:
[compare.txt](evidence/search-probe-2026-11-26/compare.txt).

Median latency in µs:

| Query shape | Unified DB 2026-11-25 | Unified DB now | Elasticsearch | Meilisearch |
|---|---|---|---|---|
| Load (s) | 11.9 to 14.4 | 12.2 to 14.5 | 2.6 | 9.0 |
| Common term | 1,281 to 1,456 | 1,555 to 1,591 | 1,253 | 295 |
| Rare term | 164 to 173 | 164 to 171 | 1,016 | 253 |
| Two terms, both required | 1,483 to 1,633 | 1,607 to 1,632 | 1,188 | 445 |
| Two terms, either | 1,277 to 1,312 | 1,291 to 1,335 | 1,289 | not supported |
| Prefix | 203 to 213 | 207 to 217 | 1,085 | 238 |
| One typo | 1,453 to 1,528 | 1,435 to 1,644 | 1,273 | 229 |
| Phrase | 1,431 to 1,484 | 1,543 to 1,560 | 1,315 | 224 |
| Term with a category filter | 2,821 to 2,962 | 2,988 to 3,058 | 1,242 | 274 |
| Term with category counts | 5,268 to 5,704 | 2,560 to 2,674 | 1,697 | 659 |

Category counts are about twice as fast as before and now 1.5 to 1.6 times Elasticsearch,
down from 3.5. The other shapes did not change beyond run-to-run noise. Unified DB is
faster than Elasticsearch on rare terms and prefixes, level with it on OR, and within 1.2
to 1.3 times on broad terms, AND, typos and phrases; a phrase's p95 is still about 46 ms.
The category filter is 2.4 times Elasticsearch. Meilisearch is faster than both on every
shape except rare terms and prefixes, where Unified DB leads.

### Search after equality filters (2026-11-26)

Index groups now stay in the block cache, and common equality filters are checked by facet
code ([facet-counts.md](facet-counts.md)). Same VM, limits, documents and queries as above,
Unified DB at 4889ea0, two runs. Elasticsearch and Meilisearch were not re-run: the table
reuses their numbers from the run above. Both Unified DB runs returned the same total and
first ten as the reference for every query. Output:
[compare.txt](evidence/search-probe-2026-11-26b/compare.txt).

Median latency in µs:

| Query shape | Unified DB before | Unified DB now | Elasticsearch | Meilisearch |
|---|---|---|---|---|
| Load (s) | 12.2 to 14.5 | 12.6 to 19.9 | 2.6 | 9.0 |
| Common term | 1,555 to 1,591 | 1,500 to 1,591 | 1,253 | 295 |
| Rare term | 164 to 171 | 170 to 171 | 1,016 | 253 |
| Two terms, both required | 1,607 to 1,632 | 1,623 to 1,673 | 1,188 | 445 |
| Two terms, either | 1,291 to 1,335 | 1,345 to 1,362 | 1,289 | not supported |
| Prefix | 207 to 217 | 219 | 1,085 | 238 |
| One typo | 1,435 to 1,644 | 1,394 to 1,533 | 1,273 | 229 |
| Phrase | 1,543 to 1,560 | 1,561 to 1,707 | 1,315 | 224 |
| Term with a category filter | 2,988 to 3,058 | 1,142 to 1,144 | 1,242 | 274 |
| Term with category counts | 2,560 to 2,674 | 2,007 to 2,054 | 1,697 | 659 |

The category filter is 2.6 times faster and now slightly faster than Elasticsearch, down
from 2.4 times slower. Category counts gained about 20% from the cached index groups and are
1.2 times Elasticsearch. The other shapes did not change beyond run-to-run noise; the first
run's 19.9 s load is an outlier against 12.6 s in the second. A phrase's p95 is still about
46 ms. Meilisearch remains faster on every shape except rare terms and prefixes.

## Secure concurrent evaluation runner (2026-11-26)

The Rust `db-eval` runner adds disposable Docker resource profiles, authenticated
TLS adapters for all five engines, 1/8/32-client matrices, raw scheduled/service
latencies, correctness checks and operational recovery exercises. Historical
probes above retain their original configurations and are not relabeled as
fresh secure comparisons. See [methodology](evaluation.md) and
[findings and execution limits](evaluation-findings.md).
