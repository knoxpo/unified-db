# Requirements and release evidence

The implementation is experimental. The companion PRD and technical design are
requirements references, not evidence that a capability ships or passes a gate.
The approved implementation plan governs differences, including per-value and
control-flow provenance instead of a transaction-wide volatile-read guard.

Status vocabulary:

- **Partial**: executable coverage exists, but the complete requirement is not certified.
- **Pending**: release evidence has not been established.
- **Deferred**: intentionally outside the single-node private preview.

Passing a unit test does not pass an entire acceptance gate. Update this file
with actual commands, environment, fixture versions, and artifacts before a
release; do not replace pending results with estimates.

## Requirement ownership and verification

| Requirement | Implementation boundary | Required evidence | Status |
| --- | --- | --- | --- |
| R01 One core | Core facade and all adapters | Cross-interface canonical identity and commit outcome, A01 | Pending |
| R02 Rust native | Workspace dependency graph | No independent authoritative database service, A01 | Pending |
| R03 Catalog and types | Versioned descriptors and codecs | Stable identity, atomic DDL, dependency invalidation, A02/A12 | Pending |
| R04 Relational core | SQL compiler and core executor | Supported syntax/types, nulls, overflow, joins, constraints, A02/A04 | Partial: exact mixed-scale numeric ordering and fallible sorting verified; ON DELETE CASCADE/SET NULL covered by targeted tests only, not by seeded concurrent histories; complete operator vectors remain open |
| R05 Direct KV | Core transaction facade | Lookup, put, delete, scans, multi-get, CAS parity, A01/A02/A09 | Pending |
| R06 Native graph | Canonical edge rows and adjacency | Endpoint races, tenant checks, cycles and budgets, A03/A05 | Partial: 100 histories each for edge insert/update/delete with canonical/adjacency parity; endpoint changes on existing collections and cascading edge deletes covered by targeted tests only; broader graph cases remain open |
| R07 JSON validation | Schema registry and mutation pipeline | Positive/negative subset vectors, structured safe errors, A02/A03 | Partial: 53 value vectors, 8 invalid and 4 unsupported definitions; versioned native/SQL rollback, reference and exact-object recovery checks pass; full subset qualification remains open |
| R08 Queryable JSON | Expression evaluator and JSON indexes | Missing/null, numeric semantics, containment and array oracle, A03/A05 | Pending |
| R09 Lexical search | Native postings and ranking | Term/phrase/boolean/prefix and authorized BM25 oracle, A05/A09 | Partial: postings-backed answers equal the exhaustive authorized-corpus reference bit for bit, with analyzers, fuzzy, wildcard, boosts, facets, histograms, statistics, index-narrowed filters, term suggestions and highlighting; unmeasured, one short fuzz pass |
| R10 Search visibility | Transaction overlay and publication | Own writes, old snapshots, merge/recovery equivalence, A04/A05/A06 | Partial: own writes, a pinned snapshot, index rebuild, checkpoint and reopen agree with the reference; concurrent-merge and fault-injected recovery cases for search remain open |
| R11 Unified planning | Bound plans and executor | Cross-model result equivalence and safe EXPLAIN, A02/A09/A13 | Pending |
| R12 Transactions | Transaction coordinator | Savepoints, failure boundaries, all-index atomicity, A04/A05/A08 | Pending |
 interleaved and 150 real-thread histories of 3 to 8 transactions over up to 64 keys with point reads, range scans (limited and not), puts and deletes pass the independent strict checker; 1,700 histories across 17 paths including native/SQL/JSON-routine protocol AtomicBatch; broader variants remain open |
| R14 Durable acknowledgment | WAL, publication and recovery | Every boundary plus at least 1,000 randomized crash cycles, A06 | Partial: a simulated disk (`SimFs`) under the store drops unsynced bytes and directory entries and tears unsynced 512-byte sectors; 400 single-thread and 100 concurrent group-commit crash seeds run by default (4,500 in soaks) with no acknowledged loss; 1,000 opaque-store and 1,000 full-core seeded cycles plus explicit append/checkpoint boundaries passed; physical durability remains unqualified |
| R15 Volatile contents | Provenance and persistence capabilities | Canary inspection of every database-controlled output, A07/A10 | Pending |
| R16 Durability boundaries | Transaction write mode | Mixed writes and durable-to-volatile constraints rejected, A07/A08 | Pending |
| R17 Native indexes | Derived mutations in canonical commit | Index/scan equivalence and fallback matrix, A02/A05 | Pending |
| R18 Index lifecycle | Index generations and catalog | Interrupted build, unique failure, drop and retained snapshots, A12 | Partial: blocking create/drop/rebuild, failed builds, cancellation before rebuild and snapshot/reopen parity and crash at index publication passed; online mid-scan interruption is not applicable to blocking builds |
| R19 Row triggers | Shared mutation pipeline | Deterministic order, all entry points, failures and recursion, A08 | Pending |
| R20 Routines | Bounded interpreter | Typed values, invoker rights, budgets and provenance, A08/A09 | Pending |
| R21 Outbox | Ordinary durable rows | Atomic source/outbox visibility; no exactly-once external claim, A16 | Partial: atomic publication, ordinary snapshot/key pagination, normalized-write receipt replay/expiry/reopen passed; commit-order cursors/managed delivery deferred |
| R22 Batches | Transactional batch executor | Explicit atomic versus chunked outcomes and validation parity, A08 | Partial: protocol AtomicBatch matrix, 300 overlapping histories, bounds/rollback/replay/restart, and ingestion progress cases pass; broader variants remain open |
| R23 Streams and idempotency | Protocol, receipts and bounded queues | Digest mismatch, replay, disconnect, cancellation, expiry, A08/A16 | Partial: SDK chunk replay/reconnect/cancel/offset and byte bounds; concurrent duplicate pairs and deterministic replay ordering and 25 lost-response reconciliations pass |
| R24 Session trust | mTLS server authentication | Certificate mapping, immutable tenant, expiry and revocation, A09/A10 | Pending |
| R25 Authorization | Core policy evaluation | Two-tenant parity, hidden predicates/paths and revocation, A09 | Pending |
| R26 Audit | Administrative metadata events | Redaction, bounded failure handling, independent read access, A09/A10 | Partial: separate encrypted audit log bounded by age and bytes, per-database policy, events synced with their commits, pre-admission failures coalesced per network; tests cover budget, policy, fault outcomes, backup and the coalesced tally. Redaction review and independent read access remain open |
| R27 Replication | Future durable consensus groups | Fenced leadership, minority rejection, A14 | Deferred: G3 |
| R28 Sharding | Future ownership and coordinator | Recoverable global outcome and serializability, A15 | Deferred: G4 |
| R29 Distributed queries | Future distributed executor | Snapshot/watermark semantics and policy parity, A14/A15 | Deferred: G3/G4 |
| R30 Deployment | Server and admin CLI | Install, readiness, shutdown, diagnostics and runbooks, A10/A11 | Pending |
| R31 Backup/restore | Storage snapshot and recovery | Isolated 10 GiB restore, logical checks and measured recovery, A11 | Partial: 10 small opaque-store backups verified; 10 GiB/model verification pending |
| R32 Maintenance | Checker, rebuild, keys and versions | Key rotation, interrupted maintenance, upgrade/rollback exercises, A11/A12 | Pending |

## Acceptance gates

| Gate | Required result | Evidence state |
| --- | --- | --- |
| A01 | One canonical core across APIs | Pending |
| A02 | Exact supported query/type semantics | Pending |
| A03 | JSON validation and bounded graph correctness | Partial: ordinary schema vectors/version pinning/rollback and edge histories pass; full gate remains open |
| A04 | Serializable checked histories for every mutation path | Partial: wide interleaved and real-thread histories with range reads now pass as well; 1,700 histories across 17 paths pass, including 300 protocol AtomicBatch histories; broader variants and internal autocommit timing remain open |
| A05 | Snapshot-equivalent indexes, search and scoring | Partial: ordered/JSON/text lifecycle and recovery match canonical scans/independent BM25 at tested snapshots; full gate remains open |
| A06 | No acknowledged loss or partial recovery in the fault model | Partial: a crash model below the store (SimFs) found and fixed four recovery defects (group-commit batches left several unsynced records, a write failing partway could look settled, a record whose shared first sector never landed read as damage, and a tail cut at a trailing zero byte hid later acknowledged records); 1,000 full-core seeded cycles and explicit append/checkpoint boundaries now supplement 1,000 opaque-store cycles; automatic-checkpoint manifest faults keep every acknowledged commit; a background-checkpoint crash model (5,000 seeds once, 100 per test run; 823 of the 5,000 died with a checkpoint started and not yet installed) keeps every acknowledged commit and receipt; physical power loss remains open |
| A07 | No unintended volatile persistence, safe quota/mixed-write failures | Pending |
| A08 | Correct bounded routines, batches and deduplication | Partial: batch matrix/history/replay-ordering and ingestion cases pass; complete routine/trigger/transport fault coverage remains open |
| A09 | Cross-interface authorization and no hidden-value leakage | Pending |
| A10 | Fuzzing, overload, TLS, encryption, redaction and security triage | Partial: a `write_path` target (engine against a map with savepoints) was added and ran 500 uninstrumented inputs, the server now decodes frames through the fuzzed `wire::decode_payload`, and CI gains a two-minute smoke run per target and the security check (not yet run in CI); 12,288 deterministic smoke cases and 1,800-second coverage-guided passes ran per target (json, wire, sql); a later sql pass found a binder stack overflow on deep infix chains, now fixed with a regression and a clean rerun; sustained campaign and security review pending |
| A11 | Verified 10 GiB restore, rotation, upgrades and disk-full drills | Partial: small opaque-store backups passed; release exercise pending |
| A12 | Safe index lifecycle and integrity checker | Partial: deterministic blocking lifecycle, failed build, pre-cancel, reopen integrity and crash-at-publication (absent or complete, never partial) cases pass; builds are blocking, so no online mid-scan interruption exists to test |
| A13 | Reproducible workloads with three repeats and raw evidence | Partial: macOS release run completed 5 profiles × 3 repeats × 100 operations, all 1,500 successful; native Linux/SSD qualification remains open |
| A14 | Replication fault histories | Deferred to G3 |
| A15 | Sharded transaction and ownership fault histories | Deferred to G4 |
| A16 | Pollable outbox and receipt behavior; later CDC | Partial: ordinary outbox plus protocol batch/chunk replay, restart, no-write and 25 lost-response reconciliations (receipt lookup, single application on replay, restart) tested; CDC/managed delivery deferred |

G0 requires the working commit/flush/publish/recover path and cross-model proof.
G1 requires all MVP portions of A01–A13 and A16, supported operator/type matrices,
an install and restore runbook, and explicit platform limits. A known isolation
defect, unauthorized disclosure, or acknowledged loss within the fault model
blocks release. No time estimate or feature count overrides a correctness gate.

## Current verification tools

`db-sim` implements an independent exact serial-order checker over scalar keys.
It checks point and missing reads, ordered range scans with limits, writes,
deletes, compare-and-set outcomes, read-your-writes, and optional final state.
Strict mode additionally honors nonoverlapping transaction real-time order.
Aborted transactions publish no changes. A bounded search reports
`Inconclusive`, never success, when it cannot finish.

The deterministic scheduler preserves each actor's program order and accepts an
explicit seed. Its PRNG is for reproducible tests only, not cryptography.

The reference model is intentionally independent of the production conflict
algorithm. It is not a proof of the entire database, does not model host power
loss, and cannot replace codec, security, provenance, or search relevance tests.
