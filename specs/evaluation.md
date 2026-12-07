# Reproducible service evaluation

`db-eval` is the Rust comparison runner. It uses disposable, labeled Docker
containers and volumes, verified TLS, separate setup/workload identities,
deterministic fixtures, independent query checks, and raw per-attempt CSVs.
This is development evidence on one Docker VM, not a production certification.

The completed representative stage, exact reproduction command, scorecards and
limitations are indexed in
[the 26 November evidence](evidence/evaluation-2026-11-26/README.md). That stage
explicitly tuned single-database service admission; the default-settings
command below remains useful for preserving default capacity refusals.

## Build and run

Run from the repository root. Docker, OpenSSL, Rust 1.93.1, and sufficient disk
space are required. Existing containers and volumes are never adopted. Cached
competitor references are PostgreSQL 17 Alpine, Redis 7 Alpine, Elasticsearch
8.17.0 and Meilisearch 1.12; this compares these explicitly recorded versions,
not an unspecified latest release. Pull/review other versions separately before
changing these defaults. Old competitor releases are not security endorsements.

```sh
docker build -f docker/evaluation.Dockerfile -t unified-db-eval:local .
cargo build --release --locked -p db-eval
# Harness validation only; never eligible for a competitive claim.
target/release/db-eval --output /tmp/evaluation-smoke \
  --smoke --seconds 1 --repeats 1 --rows 1000 --clients 1 \
  --profiles constrained --cases get,durable_put,phrase,facet --rate 20
# Staged, full-length measurements (roughly 66 minutes plus setup and checks).
target/release/db-eval --output /tmp/evaluation-stage \
  --seconds 60 --repeats 3 --rows 100000 --clients 8 \
  --profiles service,constrained --cases get,durable_put,phrase,facet --rate 0
# Complete secure matrix: about 15 hours of measurement, plus setup/checks.
target/release/db-eval --output /tmp/evaluation-full --overhead
# Derive per-run ranges and phase-scoped resource summaries from sealed results.
cargo run --locked -p db-eval --example scorecard -- \
  /tmp/evaluation-stage /tmp/evaluation-stage-scorecards
```

The output must not exist. Each engine image is resolved once to an immutable
local SHA-256 image identity before any container starts. All runs use that
identity; `image-pins.json` and image inspection evidence retain the registry
references/digests too. A missing image fails explicitly; there is no fallback
engine, smaller fixture, or weaker security profile.

The service profile sets 2 CPUs, 6 GiB memory, and no swap; the constrained
profile sets 2 CPUs, 1 GiB and no swap. Engines run sequentially within one
runner. Do not run multiple suites concurrently. Other Docker services and
host applications can still cause interference; resource evidence and host
load must be assessed before interpreting differences. The host-side Rust
load generator is outside server quotas; its CPU/RSS samples are separate.

## Workloads and fairness

| Family | Engines | Operations |
|---|---|---|
| Volatile | Unified DB, PostgreSQL, Redis | Point get, put, 80/20 get/put |
| Expiration | Unified DB, Redis | Refresh a one-hour TTL; expiration visibility has separate core tests |
| Durable relational | Unified DB, PostgreSQL | Update, group index, 10-key IN, key join, ordered LIMIT 10, atomic batch |
| Search | Unified DB, Elasticsearch, Meilisearch | Common/rare term, AND, OR, prefix, typo, phrase, category filter, category facet |

`capabilities.csv` records unsupported combinations as N/A. Meilisearch OR is
N/A. Redis persistence is disabled and never enters the durable comparison.
PostgreSQL UNLOGGED survives a clean shutdown and can enter persistence; it is
explicitly different from Unified DB memory-only. Both SQL engines use
serializable transactions. Setup uses separate administrative credentials;
workloads cannot create tables, alter service settings or use administrative
commands. A live denial check must pass before measurement.

Relational fixtures contain unique `code`, an ordered group index, and a parent
table for joins. Full initial payloads are verified independently in bounded
chunks. The batch case sends up to 1,000 actual replacements/updates under one
atomic boundary; full-size fixtures use 1,000, small smoke fixtures may use fewer.
SQL statements, native protocol operations and RESP have different client and
execution costs; this is a comparison of these APIs, not an instruction-count
comparison. Constraint, foreign-key and mixed-model correctness have separate
workspace tests; these are not independent benchmark cells yet.

Search reuses the existing probe's generated document corpus and nine query
shapes. Every exact query is checked against an independent token/posting oracle
before timing, including match membership, exact total and category facet counts.
Every timed response is checked for a bounded, unique, well-formed page.
Ranking is engine-specific. Meilisearch uses its own matching/ranking rules and
estimated totals: its measurements are explicitly excluded from exact-search
comparison charts. No estimated count is accepted as an exact match.

## Reading the artifacts

- `manifest.json`, `source-files.json`, `image-pins.json`: build, lockfile,
  tracked and untracked source hashes, environment, matrix and semantic contracts.
- Each run: image metadata, initial fixture digest/verification, authorization
  check, search validation answers, load/visibility time and resource samples.
- Each cell: per-worker attempt CSVs, scheduled/issued/unissued request counts,
  errors, service and queue-inclusive p50/p95/p99/max latency, successful throughput.
- `report.md`, `results.json`, `throughput.svg`: per-cell results. Repeats remain
  separate; neither percentiles nor successful and failed samples are averaged.
- `SHA256SUMS`: sealed evidence files, excluding `private/`. Never distribute
  `private/`: it contains ephemeral test credentials and private keys. Engine
  logs are redacted and inspection evidence omits credential environment values.

A positive `--rate` schedules an aggregate offered load across workers. Delay
between scheduled and actual start is included in response latency. Workers
stop at the measurement deadline; unissued slots are recorded and invalidate
an achieved-load comparison. A zero rate measures closed-loop saturation and
makes no open-loop tail-latency claim. All attempts and successful attempts have
separate latency distributions. Timeouts and unknown outcomes stop that worker;
unknown writes are never retried by the driver. The existing Unified DB SDK
can retry internally; latency includes its retries, but their count is currently
unobservable and reported as null rather than zero. Worker samples are bounded
to one million each; rate times duration is bounded to ten million scheduled slots.

Resources include cgroup memory/peak/OOM counters, CPU and I/O counters,
container statistics, process status, host load and separate driver CPU/RSS.
These are virtualized/container observations, not physical SSD amplification or
power-loss evidence. Opening a new process never claims a cold OS cache.

After relational cells, process exercises verify an acknowledged marker and row
counts across clean shutdown and SIGKILL. Unified DB durable runs also take an
encrypted backup, restore to an independent directory and run core integrity
checks. Full byte/digest restore verification and ambiguous-I/O behavior remain
separate simulator/core tests. SQL/Redis/search services are not interchangeable
backup or availability systems. Server replication and high availability remain
outside this implementation.

## Limits and remaining matrix

The default runner does not yet orchestrate the existing 10M-row `cold_memory`
probe or an equivalent PostgreSQL 10M storage probe. Keep those as separate
resource-constrained evidence until integrated. Mixed SQL/search/graph atomic
workloads remain in the existing `db-sim` benchmark; do not compare them against
a partial operation on another engine. Certificate rotation, disk-full campaigns,
long soaks, dedicated Linux hardware, physical power loss and independent runtime
security review need their own executed evidence. A stage covering fewer sizes,
clients or workloads does not pass the complete matrix.

If interrupted, missing `results.json`/`SHA256SUMS` means incomplete evidence.
A forced termination may leave run-owned resources. Their names are
`udbeval-PID-SEQUENCE` and matching `-data` volumes. Inspect the
`udb-eval.owner` label and remove only resources matching that exact owner.
The runner never removes pre-existing or differently labeled resources.

## Explicit single-database admission experiment

The first default-configured 100k search load returned `ResourceLimit`. Device-
sized limits cap each database's admission at 256 MiB so hosting more databases
does not multiply a whole-device allowance. That protection is not removed.
For a separately labeled single-database service experiment, pass
`--unified-service-admission-bytes 1073741824` (accepted range 64 MiB–2 GiB).
Only Unified DB's **service** admission changes; its 6 GiB/2-CPU hard limits,
cache/layer policy, security/durability checks, and every constrained-profile
setting remain fixed. `tuning.json` and each native run's `server-limits.json`
record the exact settings. Never mix this result with an unlabeled default run.

KV fixtures contain only a primary key and payload on all three engines, with
no SQL-only secondary indexes. Redis loads use atomic MSET batches of up to
1,000 keys; SQL loads and native batches also use up to 1,000 rows per request.
The durable relational fixture keeps its UNIQUE and ordered indexes. Data
footprint snapshots use `du -sk` on the active data directory and preserve the
container filesystem's `df -Pk` output. Directory allocation and cgroup I/O
counters are not physical-host write amplification. Application-level encryption
at rest is built into Unified DB; encryption of competitor/backing volumes is
not established by this lab. The secure main track means authenticated, verified
TLS transport, not identical security/durability capabilities across engines.

Protocol implementations follow the bounded subsets documented by
[PostgreSQL](https://www.postgresql.org/docs/current/protocol-message-formats.html)
and [Redis RESP](https://redis.io/docs/latest/develop/reference/protocol-spec/).

Each cell's `phase.json` and every resource sample share one process-monotonic
clock. This permits CPU/I/O/RSS correlation with the timed window while excluding
fixture verification and warmup. Resource sampling is approximately once per
second and includes observer overhead; sampled maxima are not unsampled hardware
peaks. The driver binary hash is recorded separately in `driver-binary.json`.

After point-write and 80/20 mixed cells, the runner replays the deterministic
worker streams against successful/failed samples and checks the **complete last
acknowledged value for every measured key that was successfully written**.
Verification runs through new workload-identity connections after the timed
phase and is recorded in `post-writes.json`; it does not inflate throughput or
latency. Unknown outcomes skip this check and invalidate the run. This is
end-state validation, not a claim that every overwritten intermediate value is
retained. Overlapping batch histories retain their separate core/simulator
atomicity tests.
