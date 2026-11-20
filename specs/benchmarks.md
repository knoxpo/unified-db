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
