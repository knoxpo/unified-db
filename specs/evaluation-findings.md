# Evaluation findings — 26 November 2026

This is an engineering assessment of the experimental checkout, not an
independent security approval or a production-readiness certificate. The new
user-authorized evaluation supersedes the older pause recorded in the security
history. Reproduction and interpretation rules are in [evaluation.md](evaluation.md).

The [27 November search follow-up](search-performance-fixes.md) supersedes the
open phrase and 100k constrained-search findings below: phrase throughput rose
about 4×, and all three constrained loads now complete. It also records increased
load/storage cost, unchanged facet performance and remaining scaling limits.
The measurements on this page remain the historical 26 November results.

## Verified fixes

| Priority | Finding | Change | Evidence |
|---|---|---|---|
| P1 | Eight vulnerability advisories in the exact dependency graph, including legacy S3 TLS/certificate/HTTP dependencies and the URL parser | Remove the S3 SDK's legacy `rustls` feature while retaining its supported default HTTPS client; update `url` to 2.5.9 | Fresh before/after RustSec reports under `evidence/evaluation-2026-11-26/`; eight vulnerability advisories become zero |
| P2 | A single oversized decoded partition/block could remain cached beyond the configured budget, including a zero budget | Serve oversized parts without caching; allow eviction of the final entry when the budget shrinks | `oversized_parts_do_not_exceed_the_cache_budget_or_evict_hot_parts`, plus existing cache/read/compatibility tests |
| P2 | Security evidence assumed exactly six SBOMs although the workspace had grown | Derive expected component names from locked Cargo metadata; require exact set equality and reject duplicate files/components | Security-evidence inventory growth/missing/duplicate regressions; nine actual SBOMs generated |
| P2 | Payload-only updates preserving UNIQUE claims fenced the entire table and caused false conflicts between disjoint workers | Skip unchanged unique claims while retaining canonical-row conflict detection and checks for new/changed claims | Failing/passing invariant regression and three default-setting post-fix service repeats; approximately 3× useful throughput |

The runtime dependency fixes preserve the Rust 1.93.1 requirement and existing
public interfaces and database formats. Removal of the legacy TLS feature does
not remove HTTPS from S3. Server/object-storage tests exercise the remaining
client. Native client/server TLS keeps its explicit Ring provider selection.

## Open release blockers and architectural risks

| Priority | Issue | Assessment and next action |
|---|---|---|
| P1 gate | RustSec denies two remaining warnings: `lru 0.16.4` panic-safety unsoundness and unmaintained `pin-utils 0.1.1` | The strict audit still exits **1**. They enter through the pinned AWS SDK/Smithy graph. The `lru` use inspected is the SDK's S3 Express identity cache; this is not a demonstrated exploit in Unified DB. Do not waive the audit or claim a complete security pass. A newer S3 SDK requires Rust 1.94.1; toolchain migration or another maintained compatible dependency solution needs separate validation. |
| P2 | Cache budgets are process-wide and the last database setting limits changes both shared caches | This is documented current behavior, not a newly proved isolation exploit. Before hosting databases with independent budgets, define a process memory pool with explicit ownership/shares and test mixed-budget databases under concurrency. Cache entry keys already distinguish open-run instances; budget ownership and data authorization are different concerns. |
| P2 | Checkpoint/merge backpressure can produce multi-second commit stalls | Earlier evidence is a hypothesis guide, not fresh proof for this build. Correlate staged p99/max with cgroup I/O, checkpoints and merges before changing scheduling or retention. Do not weaken durability to improve a score. |
| P2 | Phrase-query tail latency and cache mutex contention | Prior phrase p95 and single-reader evidence do not establish the concurrent cause. Use the new concurrent phrase cells and resource samples, then profile a reproducible offending query. Preserve exact matching and authorized ranking. |
| P2 | Memory admission is an estimate; shared caches, retained versions and allocator costs differ from RSS | Use cgroup peak/OOM and process samples together. A resource-limit refusal is a legitimate constrained-profile result, not authorization to raise the cap. |
| Operational | Local Docker shares CPU, memory, page cache and storage with the host and other services | Existing services are left intact. Record interference, preserve repeat variation, and repeat on quiet dedicated Linux before adopting an SLO. |

## Security and operational evidence boundaries

The runner verifies TLS peers, uses setup and workload identities separately,
and actively verifies denial of an administrative operation for each workload
identity. Unified DB's measured PID 1 must run as UID 65532 after volume/key
initialization. Its database key remains private and outside the data/backup
directories. Credentials and the CA signing key remain outside sealed evidence.
Redis and search engines do not implement Unified DB's complete tenant,
field/JSON-path, provenance or serializable cross-model semantics.

The workspace's existing tests cover tenant/field/JSON denial, revocation,
provenance across rollback, volatile payload/receipt exclusion, scoped caches,
bounded parser/protocol input, cryptographic/storage framing, unknown commit
outcomes and recovery. Passing these tests is bounded evidence, not proof of
absence of vulnerabilities. The new service exercises add clean shutdown,
SIGKILL, acknowledged-marker/row-count recovery, and isolated encrypted restore
with an integrity check. They do not simulate physical power failure.

The fresh post-fix security inventory is tied to Cargo.lock SHA-256
`8d1b8b620608b83accc815b0ad31c34fc226c2be7094f9815eb678f908e6bf68`,
RustSec commit `c9f6c91a44dbad9d71742329e9df061279f9c4be`, 1,568 advisories,
zero vulnerability advisories and two denied warnings. The generator still
reports named-license metadata warnings; license/tool supply-chain approval
and artifact signing remain open. See the preserved summary rather than
carrying this result forward to a changed lockfile.

## Staged execution

The user selected representative full-length measurements within several hours.
The completed stage used 100k records, eight clients, three independent
repeats, both resource profiles, and get/durable-update/phrase/facet cells at
closed-loop saturation, with 60 seconds per measured cell and randomized engine
order. It produced **60 timing cells and three search-family load refusals**.
Six PostgreSQL durable timing cells are ineligible because they contain
serialization conflicts; 12 Meilisearch cells are engine-specific. The runner
exited **1**, deliberately preserving failed/ineligible outcomes. There is no
complete-matrix or all-green benchmark claim.

The [scorecards](evidence/evaluation-2026-11-26/staged/scorecards.md) show per-run
ranges of throughput, p50/p95/p99/max and unsuccessful attempts. The
[per-repeat report](evidence/evaluation-2026-11-26/staged/report.md),
[raw result summaries](evidence/evaluation-2026-11-26/staged/results.json),
[chart](evidence/evaluation-2026-11-26/staged/throughput.svg) and
[evidence index](evidence/evaluation-2026-11-26/README.md) preserve interpretation
and reproduction details. Raw worker CSVs and resource traces remain in the
2.8 GiB `target/evaluation-final-stage-2026-11-26/` artifact, sealed by SHA-256;
private credentials are excluded from that seal and from committed evidence.

### What the measured service cells show

| Operation | Unified DB successful ops/s | Peer successful ops/s | Interpretation |
|---|---:|---:|---|
| Volatile point reads | 25,006–27,314 | Redis 27,261–32,430 | Same id/body fixture; TLS; persistence disabled for Redis; different authorization/provenance guarantees |
| Durable payload updates | 6,966–7,641 | PostgreSQL 17,874–18,899 | PostgreSQL recorded 18 serialization conflicts across three repeats and is ineligible for a winning comparison; its raw speed still identifies optimization headroom |
| Exact phrase query | 182–211 | Elasticsearch 3,033–3,196 | Exact matching documents/counts verified; rankings are engine-specific; native p99 397–439 ms versus Elasticsearch 33.3–34.1 ms |
| Exact facet query | 743–810 | Elasticsearch 3,398–3,447 | Exact result checks passed; native p99 55.7–56.4 ms versus Elasticsearch 29.7–30.7 ms |

Meilisearch service phrase rates were 9,895–10,792/s and facets 2,780–3,147/s,
but its matching/count semantics are labeled engine-specific. These rates are
not an exact-count winning comparison. PostgreSQL point reads used explicitly
labeled UNLOGGED tables; this is not equivalent to native memory-only storage.
Native service admission was explicitly **1 GiB** for this single-database
experiment inside the **6 GiB** hard limit. Default admission had refused the
100k search load; the separate default-setting write before/after evidence
below did not use this tuning. Engine versions are pinned reference versions,
not a claim to benchmark the latest releases.

### Constrained capacity and resource evidence

With **2 CPUs, 1 GiB hard RAM and no swap**, native point reads achieved
27,219–27,395/s and durable updates 7,524–7,599/s, with zero operation errors.
The 100k search load was refused with `resource_limit: instance memory` in
**all three** default-admission repeats. There is no native constrained search
speed score. Elasticsearch completed its exact search cells; Meilisearch
completed its engine-specific cells. PostgreSQL durable cells recorded 25
conflicts across the constrained repeats, also ineligible.

During native service phrase phases, sampled cgroup memory maxima were
1,529–1,546 MiB and CPU usage was approximately 2.00 cores. Facet phases used
1,379–1,401 MiB and approximately 2.00 cores. Profile candidate processing and
locking next; CPU saturation alone does not identify their relative costs.
Native constrained writes reached sampled cgroup maxima of 957–1,010 MiB;
memory pressure warrants larger-fixture validation even though these cells
completed. Meilisearch constrained search reached roughly 1,021 MiB, which
includes reclaimable page cache. No sampled measured-phase OOM kills occurred.

[Resource summaries](evidence/evaluation-2026-11-26/staged/resources-summary.json)
separate cgroup current/peak, CPU, PID 1 RSS and driver RSS. **PID 1 is an init
wrapper for some peers**, so its RSS is not a database-process comparison.
Cgroup peak includes preparation; phase-scoped current is sampled, not an
exact peak. The host driver also retains samples and its RSS is outside server
quotas. Logical data-directory sizes and cgroup block I/O are preserved; they
do not establish physical-device write amplification. Dedicated database
process-tree RSS, checkpoint/merge attribution, per-update visibility delay,
overload queue-delay curves and ranking-quality metrics remain unestablished
by this closed-loop stage.

All 24 relational recovery exercises passed their expected acknowledged-marker
and row-count checks after clean shutdown and process kill. Volatile native
contents cleared; PostgreSQL UNLOGGED contents survived clean shutdown and
cleared after crash as labeled. Six native isolated backup/restore checks
passed: backup 0.281–0.534 s and restore/integrity check 3.095–4.199 s. These
small-fixture timings are not production RTOs. Full byte/digest recovery and
ambiguous-I/O semantics have separate simulator/core tests; process killing
does not establish physical power-loss durability.

The 1M-row cells, full 1/8/32-client matrix, remaining full-length query shapes,
authenticated plaintext-overhead measurements, 10M storage comparison, long
soaks, disk-full campaign, certificate-rotation campaign and independent runtime
review remain pending. Small smoke passes do not pass those gates. No production
RPO/RTO, replication, high availability, or physical-device amplification is
established by this stage.

## Ranked next work

Effort is relative implementation/validation scope, not a delivery commitment.
Migration-sensitive changes remain proposals until compatibility and rollback
are demonstrated.

| Priority | Evidence and operational impact | Next action | Effort |
|---|---|---|---|
| P1 gate | Exact-lockfile audit still denies two warnings | Validate a maintained compatible SDK graph, or propose the required Rust/SDK upgrade with rollback and S3/TLS coverage | Medium |
| P2 | Three default constrained search load refusals; tuned service search needs more than 1 GiB cgroup memory | Account separately for postings, hot records, retained snapshots and allocator overhead; evaluate disk-backed search state while preserving exact counts and canonical commits | Large |
| P2 | Native service phrase p99 397–439 ms and approximately two CPU cores used | Profile repeatable phrase cases, then reduce candidate work or contention only with exact semantic regression tests and paired reruns | Medium investigation; fix scope unknown |
| P2 | Process-wide cache ownership follows the last database's budget settings | Define process-level shares and multi-database accounting before independent tenant resource guarantees | Medium–large |
| P2 hypothesis | Native durable max response 76–114 ms in these service cells; earlier longer stalls are not reproduced here | Correlate checkpoint/merge events and retained-version pressure in longer write/mixed runs before scheduling changes | Medium investigation |
| Operational gate | Laptop VM, shared host, reference engine versions; disk-full/rotation campaigns pending | Run quiet dedicated Linux, process-tree RSS, overload, disk exhaustion, authenticated metrics/health and rotation/incident exercises | Medium–large campaign |

## Concurrent UNIQUE-fence defect found during measurement

The first full-length default service write cell (100k rows, eight disjoint-key
workers, 60 seconds) recorded 790,127 attempts: 151,375 successes and 638,752
serialization conflicts. Its successful throughput was 2,522.35 operations/s;
it is **ineligible** for a winning speed comparison because of those failures.
Raw samples and `progress-00004.json` remain in
`target/evaluation-stage-2026-11-26/` in the checkout.

`validate_insert_constraints` fenced the entire table whenever it had a UNIQUE
constraint, including payload-only updates that preserved every unique claim.
The new disjoint-payload regression failed with `Conflict` before the fix and
passes afterward. The core now skips an unchanged existing unique claim; the
canonical owner's record read still detects stale-row changes. Inserts and
changed claims retain their checks/fences; competing claims and stale own-row
regressions remain passing. Index maintenance, grants, provenance, triggers,
publication, persistence and formats retain their existing paths. All 245 core
tests pass; the post-fix full workspace reruns and timing results are preserved
in the validation evidence.

The baseline stage was intentionally interrupted for this fix. Any PostgreSQL
volatile/restart I/O error logged during that cleanup is an interrupted harness
exercise, not an engine reliability finding. Partial cells are excluded. The
baseline contains one completed repeat of the affected native write cell;
there is no claim of three baseline repeats.

### Full-length post-fix default write results

Three fresh default-configured repeats, each 100k rows/eight clients/60 seconds,
completed with **zero conflicts and zero other operation errors**:

| Repeat | Successful updates/s | Successful update p99 |
|---|---:|---:|
| 0 | 7,578.61 | 2.727 ms |
| 1 | 7,579.18 | 2.711 ms |
| 2 | 7,536.15 | 2.748 ms |

Useful throughput is about **2.99–3.00×** the preserved 2,522.35/s baseline.
The baseline is one completed repeat, not three; host interference is not
controlled. Its successful-write p99 was 1.435 ms, so this is a productive-
throughput/concurrency improvement, not an across-the-board tail-latency gain.
The before/after cell summaries are preserved alongside the failing/passing
regression evidence. The runtime data stayed under the same original default
admission settings; search admission tuning is a separate experiment.
