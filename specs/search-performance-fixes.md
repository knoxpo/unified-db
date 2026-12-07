# Phrase search and constrained search memory — 27 November 2026

This follows the representative evaluation in [evaluation-findings.md](evaluation-findings.md).
It is development evidence on the same shared Docker VM, not a production SLO.

## Completed before/after results

The service phrase workload is **3.91–4.23× faster**, with **80.5–81.7% lower
p99 latency**, comparing the conservative extremes of the three-run ranges.
The previously refused 100k constrained fixture now loads and passes both search
workloads in all three repeats. This resolves that reproduced capacity failure;
the constrained fallback remains slow.

| Workload | Before operations/s | After operations/s | Before p99 | After p99 |
|---|---:|---:|---:|---:|
| Service phrase | 201.95–205.04 | 801.87–853.48 | 405.23–416.23 ms | 76.32–79.12 ms |
| Service facets | 695.32–805.49 | 660.46–729.48 | 54.72–60.63 ms | 56.00–60.53 ms |
| 1 GiB phrase | N/A: load refused 3/3 | 19.89–20.16 | N/A | 2666.64–2728.21 ms |
| 1 GiB facets | N/A: load refused 3/3 | 14.83–15.28 | N/A | 989.09–1019.89 ms |

All **12 final timed cells** passed, with zero non-success operations and no
measured OOM kills. Each run's 300-query phrase and facet validation outputs
are byte-identical to the successful baseline, including IDs, exact totals and
facets. No speedup can be calculated for the constrained profile because its
baseline never reached measurement. Facet throughput did **not** improve: the
after range shifted downward, with overlap; these runs do not establish a
statistical cause or a universal speedup.

The tradeoff is material:

| Observation | Before service | After service | After 1 GiB |
|---|---:|---:|---:|
| Load, including schema and indexing visibility | 12.61–15.10 s | 26.96–31.51 s | 16.56–16.86 s |
| Final directory allocation | 124.09 MiB | 884.44–884.45 MiB | 556.24–556.25 MiB |
| Phrase sampled server RSS maximum | 1306.84–1323.71 MiB | 1331.77–1356.81 MiB | 536.93–560.16 MiB |
| Phrase sampled cgroup memory maximum | 1512.43–1543.92 MiB | 2434.14–2488.61 MiB | 1020.98–1021.13 MiB |

Service directory allocation grew about **7.13×** and load time roughly doubled.
The new disk postings and mask metadata have real costs; this is not a general
memory reduction. Directory allocation includes WAL and potentially overlapping
merge runs, not a fully compacted logical database size or physical device write
amplification. The cause of the service/constrained allocation difference was
not isolated. RSS is sampled, not an exact peak. Cgroup memory also includes
reclaimable file cache; constrained runs experienced reclaim pressure and stayed
within the unchanged no-swap limit. Both profiles used approximately two CPUs
during measured search.

Full latency distributions, per-run variation, resource summaries and charts:
[before scorecards](evidence/search-fixes-2026-11-27/before/scorecards.md),
[after scorecards](evidence/search-fixes-2026-11-27/after/scorecards.md),
[before throughput chart](evidence/search-fixes-2026-11-27/before/throughput.svg),
[after throughput chart](evidence/search-fixes-2026-11-27/after/throughput.svg),
[evidence index](evidence/search-fixes-2026-11-27/README.md).

## Reproduced baseline

Fresh measurements used 100k identical records, eight clients, authenticated
TLS, three independent repeats, 100 warmup operations per worker and 60 seconds
per measured cell. Service limits were 2 CPUs/6 GiB, with the previously recorded
1 GiB single-database admission override. The constrained profile remained
2 CPUs/1 GiB/no swap with default admission. No authorization or durability
checks were disabled.

| Before | Successful operations/s | p99 response |
|---|---:|---:|
| Service phrase | 201.95–205.04 | 405.23–416.23 ms |
| Service facets | 695.32–805.49 | 54.72–60.63 ms |
| Constrained search | N/A: load refused in all three repeats | N/A |

All six timed baseline cells passed exact-result checks with zero operation
errors. The three constrained failures were `resource_limit: instance memory`,
not physical OOMs. Original evidence is sealed in
`target/evaluation-search-before-2026-11-27/`.

## Verified mechanisms and changes

The original scoring accelerator kept an `Arc<StoredRow>` beside every posting.
These references pinned the whole decoded search corpus, including its word
positions, after canonical durable records had moved into runs. Its admission
charge grew with the dataset. The new retention regression failed before the
fix: a durable row was still pinned after a checkpoint under a small budget.

The accelerator is now optional and bounded by the lesser of one quarter of the
device-derived memory budget and admission minus two checkpoint layers. It is
shed completely when exhausted; admission still rejects mandatory state that
does not fit. Raising a hard limit, reducing the fixture, or dropping mandatory
index maintenance is not the fix.

New databases maintain text-to-record entries through the same canonical
mutation, snapshot, encrypted-run checkpoint and recovery paths as other
derived entries. When the accelerator is shed, exact search reads these
postings and canonical snapshot records. Paged search streams candidates and
keeps only the requested score page; the measured scalar facets retain one
representative per facet code rather than all matching decoded records.

Standalone phrases join word postings using exact 128-bit position masks for
fields of at most 128 tokens. This avoids chasing decoded per-record word maps
for the 65k–94k candidates seen in common phrases. Longer fields use the full
canonical matcher; a truncated mask cannot exclude a row. The extra 16 bytes
per cached posting are included in admission accounting and integrity checks.
The disk fallback intersects significant-word holders within each field and
then checks full positions. Other compound queries retain their existing paths.
Document frequencies still use the whole authorized corpus; exact counts and
scores retain their semantics. The positional matcher also
avoids allocating a significant-word vector per record and uses ordered
position lookups instead of repeatedly scanning each list. Stop-word gaps,
repeated words, field boundaries and slop retain the reference matcher's rules.

For requests authorized to see the whole tenant corpus:

```mermaid
flowchart LR
  A[Core authorization and snapshot] --> B{Complete bounded accelerator?}
  B -->|Yes| C[Cached postings and records]
  B -->|Shed| D{Disk text completeness marker?}
  D -->|Yes| E[Core derived entries in encrypted runs]
  D -->|Legacy file| F[Stream canonical records]
  C --> G[Exact matching, scoring and counts]
  E --> G
  F --> G
  G --> H[Requested page and facet representatives]
```

## Compatibility and boundaries

The encrypted run framing and canonical record model are unchanged. New text
entries reuse the existing derived-entry format. An additive checkpoint
completeness marker distinguishes files that actually contain text postings.
Existing snapshots without that marker remain readable: when acceleration is
shed, they derive exact holders by streaming canonical records rather than
treating absent disk postings as an empty result. They are not silently
rewritten or reindexed. Their fallback can be slower; a bounded legacy reindex
workflow is a separate follow-up. Older-binary rollback with newly written
files is not certified by these checks.

Authorization, tenant scoping, field/JSON-path checks and provenance remain
before optimized execution. Restricted-corpus queries retain their authorized
reference path. Memory-only entries remain in memory and are removed from
durable checkpoints by the existing mutation funnel. No parallel database core
or separate publication boundary was introduced.

`Database::open_with_limits` applies configured cache/admission shares before
recovery rebuilds optional acceleration. Default and hosted server databases
use it, so a larger configured service budget is not applied only after the
default budget has already shed the cache. Existing `open`, `open_in` and
`with_limits` interfaces remain available. The opt-in 100k phase probe now
closes and reopens the database and checks that configured acceleration is
retained before evaluating its queries.

These fixes do not guarantee that every query fits 1 GiB: arbitrary ordering,
distinct/ranking rules, uncoded facet values, large result sets and restricted
reference scans can need additional memory. Candidate/posting sets still grow
with their holder counts; this is not a memory-independent 1M/10M search result.
Retained snapshots, process-wide
cache ownership and multi-database budgeting remain follow-up work. Cgroup
memory includes reclaimable file cache; a high cgroup peak is not itself an OOM.
Bulk metadata/index rebuilds and full integrity rederivation still materialize
derived entries and are not
established to fit the constrained profile by these predeclared-index loads.

## Validation and reruns

Regression coverage checks cache shedding, canonical-row release after
checkpoint, scores/pages/exact counts/facets/filters, old snapshots and reopen,
and snapshots that retain the pre-shed view while later writes commit. Existing
brute-force positional tests check the optimized phrase matcher against every
choice of positions. Final core/server workspace tests passed: **678 passed,
zero failed, five ignored**. The ignored 100k recovery/phase probe was also run
explicitly and passed; the other four ignored gates remain unexecuted. Formatting
and strict workspace/all-target Clippy passed. The final scorecard-only addition
was subsequently covered by all 15 db-eval target/example tests and the same
formatting and Clippy gates; core/server code did not change after the broad run.

The explicit volatile-text regression inspects each decrypted durable run,
including older files, rather than accepting a later tombstone as proof that a
term was never persisted. The term remains searchable while live and disappears
on reopen; durable search results and integrity checks remain valid.

Additional independent tests compare compact masks to exhaustive position
choices across 8,000 generated phrase/slop cases, test the 127/128 boundary and
matches beyond the mask, and reject corrupted cached positions in integrity
checks. A first service attempt that improved throughput only marginally and
left p99 unchanged was interrupted and preserved at
`target/evaluation-search-after-2026-11-27/`; it is not the final after result.
Diagnostic phase logs isolated candidate processing as the remaining cost.
They are embedded host-side probes with a larger explicit budget, not service
performance comparisons or constrained-profile evidence.

On this macOS host, the first broad test attempt failed in two existing S3 tests
because AWS's TLS provider could not load valid native trust roots. The same
tests pass using `SSL_CERT_FILE=/etc/ssl/cert.pem`; the final broad run uses that
system CA bundle with certificate verification enabled. Its SHA-256 is
`9dae8d76e55cb08991f2b672d58999ea15560d910759c16b544f843bdffbb994`.
Application TLS defaults were not changed for this environment workaround.

Correctness-only smoke runs loaded the full 100k fixture under 1 GiB/no swap and
passed phrase/facet checks with no operation errors or OOM kills. All nine query
shapes also passed with acceleration forced off at 1,000 records. Smoke timings
are not accepted as before/after performance evidence.

Reproduction from the repository root:

```sh
docker build -f docker/evaluation.Dockerfile -t unified-db-eval:search-delivery .
cargo build --release --locked -p db-eval
target/release/db-eval --output target/evaluation-search-after-reproduction \
  --unified-image unified-db-eval:search-delivery \
  --seconds 60 --repeats 3 --rows 100000 --clients 8 --engines unified \
  --profiles service,constrained --cases phrase,facet --warmup 100 --rate 0 \
  --unified-service-admission-bytes 1073741824
cargo run --locked -p db-eval --example scorecard -- \
  target/evaluation-search-after-reproduction target/search-after-scorecards
```

The opt-in phase probe uses the identical generated corpus, without TLS or a
service cgroup. Give the fixture generator a new file path:

```sh
cargo run --release --locked -p db-eval --example search_profile_fixture -- /tmp/search-profile.ndjson
UDB_PROFILE_CORPUS=/tmp/search-profile.ndjson UDB_PROFILE_SEARCH=1 \
  cargo test --release -p db-core profile_synthetic_phrase_phases -- --ignored --nocapture
```

Each stage records actual immutable image identities, source/driver hashes,
fixture hashes, resource traces, raw worker CSVs and failed outcomes. Competitor
engines are unchanged and are not rerun in this targeted before/after study.
The broader 1M/10M and full concurrency matrix remains pending. The prior two
denied dependency-audit warnings are unchanged; the lockfile is unchanged.

The next architectural improvement should be compact persisted scoring and
position postings with streaming reads. It could reduce canonical JSON decoding
in the constrained path and the repeated text-key footprint, but needs a format
and migration proposal with bounded rebuild/recovery evidence. Legacy bounded
reindexing, large-corpus limits and shared process-wide cache accounting remain
separate work. No physical power-loss, high-availability or production-readiness
claim follows from this evaluation.
