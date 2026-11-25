# Operator verification and recovery runbook

This runbook defines the required exercises. It does not certify that they have
run. Use the actual CLI help for current command spelling and record every
result in the release evidence.

## Supported profile

The target durability profile is Linux x86_64 on local SSD with trustworthy
flush semantics. macOS is a development profile. Process-crash simulation is
not a physical power-cut test, and a CI filesystem does not establish the
durability behavior of every production device.

Use one process per database directory, an independently protected key file,
validated TLS certificates, explicit certificate-to-principal mappings, and a
restricted admin identity. A lost encryption key makes encrypted contents
unrecoverable without an independently backed-up copy of that key.

Strict no-disk memory claims additionally require verified swap, hibernation,
core-dump, and host configuration. Ordinary database no-persistence claims do
not establish those OS properties.

## Protective defaults to validate

| Resource | Limit | State | Where |
| --- | --- | --- | --- |
| Request input | 16 MiB | Enforced, configurable down | `Limits::request_bytes`, `wire::MAX_FRAME` |
| Staged transaction mutations | 64 MiB, including index effects | Enforced, configurable | `Limits::transaction_bytes`, `storage::MAX_BATCH_BYTES` |
| Statement deadline | 30 seconds | Enforced, configurable | `Limits::statement_ms` |
| Transaction lifetime | 60 seconds | Enforced, configurable | `Limits::transaction_ms` |
| Result/scan rows | 100,000 | Enforced, configurable | `Limits::rows` |
| Routine call depth | 32 frames | Enforced, configurable | `Limits::routine_frames` |
| Routine work | 1,000,000 loop steps plus shared transaction budgets | Enforced, configurable | `Limits::routine_steps` |
| Graph hops | Maximum 8 | Enforced, fixed | traversal `max_hops` check |
| Graph work | 100,000 edge expansions per query | Enforced, configurable | `Limits::graph_expansions` |
| JSON document | 1 MiB, 64 nesting levels | Enforced, fixed | `json::parse_json` |
| JSON Schema validation work | 100,000 steps | Enforced, fixed | `json::MAX_SCHEMA_STEPS` |
| File field | 2 MiB | Enforced, fixed | `object_storage::MAX_FILE_BYTES` |
| Memory budget | 40 % of physical memory or the cgroup limit, whichever is less; 40 % of 1 GiB where neither can be read | Configurable; split into block cache (1/2), partition cache (1/25), checkpoint layer (1/12 each, two live; at most 32 MiB per database when sized from the device) and admission (the rest). Shares of process-wide caches follow the last database to set its limits | `Limits::memory_bytes`, `Limits::budget` |
| In-memory data admission | What the memory budget leaves after the caches (184 MiB at 400 MiB); at most 256 MiB per database when the budget is sized from the device | Enforced, configurable; counts changes not yet in a run and their index entries, memory-only rows and their index entries, and search postings (kept in memory for every record). Rows and index entries in runs on disk do not count. An estimate, not a process-RSS ceiling | `Limits::instance_bytes` (overrides the share) |
| Checkpoint snapshot | 16 GiB | Enforced, fixed | `storage::MAX_SNAPSHOT_BYTES` |
| Durable receipt retention | 24 hours | Enforced, configurable | `Limits::receipt_retention_seconds` |
| Expired request-id horizon | 7 days after expiry | Enforced, configurable; forgotten at the next merge past it | `Limits::receipt_expired_horizon_seconds` |
| Graph hops default | 3, with elevated permission above 8 | Planned: callers pass an explicit hop count and no permission raises the maximum | none |
| Cancellation target | 1 second | Planned: cancellation is cooperative and its latency is unmeasured | none |
| Stream ingress | 8 MiB per stream | Planned: ingestion is bounded by the request and chunk limits instead | none |

These are protective defaults, not measured capacity promises. "Enforced" means
the code rejects the excess; it does not mean the limit was load-qualified. A
memory-only operation must fail safely rather than spill or evict live rows.

## Install and restore runbook

This is the procedure, not evidence that it ran at release scale.

1. Build with the pinned toolchain: `cargo build --release -p db-server -p db-admin --locked`.
2. Create the key outside the data directory: `db-admin keygen /private/dir/database.key`.
   Back the key up separately; a lost key is unrecoverable.
3. Write `server.json` (certificates, client CA, certificate-to-principal
   mappings, data directory, optional backup root) as described in the
   [server documentation](../crates/db-server/README.md), then start
   `db-server /path/to/server.json`. There is no plaintext listener.
4. Verify: `db-admin status CLIENT.json`, then `db-admin check DATA_DIR KEY_FILE`
   against a stopped instance.
5. Back up: `db-admin backup DATA_DIR KEY_FILE DESTINATION`. The command opens the
   snapshot in isolation and verifies recovery and integrity before reporting
   success. Memory-only contents are excluded.
6. Restore into a new directory, never over live data:
   `db-admin restore BACKUP_DIR KEY_FILE DESTINATION`, then
   `db-admin check DESTINATION KEY_FILE`. Keep the source backup until
   application-level verification passes.
7. Point a server config at the restored directory and start it. Reconcile any
   in-doubt writes with `db-admin outcome CLIENT.json REQUEST_ID`; never replay a
   write whose receipt lookup returns uncertainty.

The exercise below adds the measurements a release run must record.

## Backup and restore exercise

1. Quiesce destructive maintenance and obtain an authorized snapshot backup.
   Record its database incarnation, recovery frontier, format versions, key ID,
   and checksum inventory. Exclude volatile contents and report that exclusion.
2. Keep an independent backup of encryption keys under separate access control.
   The database backup must not contain unprotected master keys.
3. Restore to a fresh isolated directory, never over the live database.
   Verify versions, key access, checksums, and complete committed log continuity.
4. Run the canonical/index integrity checker. Compare row counts, typed values,
   search scores, adjacency, schemas, policies, routines, and outbox rows at the
   advertised snapshot. Verify volatile contents are absent.
5. Record backup age, restoration wall time, peak memory, bytes read/written, and
   any rejected requests. The last verified snapshot is the G1 backup RPO.
6. Repeat with the 10 GiB reference dataset before passing A11. A small fixture
   restore does not establish the proposed 30-minute target.

## Crash and corruption

Stop admitting work after an ambiguous storage failure. Reconcile unknown
outcomes by authorized receipt lookup or replay within the retention window.
Never blindly retry a non-idempotent mutation after a lost acknowledgment.

For an authentication/checksum failure, preserve the damaged directory and
diagnostics, stop unsafe startup, and restore a verified independent backup.
An incomplete final uncommitted log suffix may be recoverable; an authenticated
frame failure or missing committed data must not be silently skipped.

Test every write/flush/publication/checkpoint/manifest boundary. Record seeds
for randomized cases and preserve any failing seed as a regression. Device-loss
survival requires an independent backup; single-node local durability cannot
repair the only destroyed disk.

## Resource and service failures

- **Disk full:** stop unsafe writes, retain WAL and installed manifests, free
  only independently identified expendable files, and verify recovery before
  reopening service. Never delete live WAL to regain space.
- **Memory pressure:** reject new work within admission limits, expire leases
  explicitly, and preserve commit/rollback reserves. Do not spill volatile data.
- **Slow stream:** apply bounded flow control, then cancel or return explicit
  cursor expiry. Report already committed ingestion chunks.
- **Credential leak:** revoke the certificate mapping, invalidate authorization
  state, terminate affected sessions, rotate credentials, and inspect redacted
  audit metadata.
- **Audit unavailable:** security-changing operations fail closed if their audit
  event cannot be written: an audit write or sync of unknown outcome stops writes,
  as a data log failure does. Audit capacity never refuses a commit; the oldest
  events past `audit_bytes` or `audit_retention_seconds` are dropped instead.
- **Key rotation:** verify backup/key recovery first, rotate through the
  supported atomic storage operation, reopen using the new key, and test the
  interrupted rotation states. Preserve old backup keys for retained backups.

## Maintenance and upgrades

Only a validated READY index may serve ordinary queries. An interrupted build
stays hidden; use a correct scan fallback or an explicit error. Rebuild from
canonical data, never fabricate or silently discard canonical rows.

Take and restore-test a backup before a format-changing upgrade. Use a separate
conversion directory, record the compatibility boundary, and retain the old
directory for rollback. Do not open a new major format with an older binary.

## Release commands and artifacts

Run `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, and
`cargo test --workspace --locked`. Linux CI repeats those checks. Capture
compiler/OS/device versions and full failures. Tests that were not executed,
including parser/decoder fuzzing, are pending evidence rather than passed work.

Benchmark each agreed workload at least three times with fixed seeds, fixture
versions, policies, isolation, durability, hardware, warmup, and concurrency.
Publish p50/p95/p99, throughput, errors, abort reasons, memory, amplification,
flush/recovery time, and maintenance interference. No latency, scale, or cost
claim follows solely from Rust or the unified architecture.

## Polling the preview outbox

The preview outbox is an ordinary durable table. Write the source record and
its event row through one transaction handle, then commit once. A procedure or
row trigger may perform both writes; any statement failure must roll back its
partial writes before a surviving transaction commits. The outbox correctness
fixtures exercise this behavior, receipt replay, and recovery.

Poll using a read transaction and application-defined ordering, for example:

```sql
SELECT id, source_id, payload FROM outbox WHERE id > $1 ORDER BY id LIMIT $2
```

Keep pages in the same snapshot and retain the last returned key only while
that snapshot is valid. Starting a new poll after an old high-water key requires
a producer guarantee that later committed events have higher keys. Otherwise a
later insertion with a lower key can be missed. An application-assigned ID is
not a database commit-order cursor. Consumer retries must handle duplicate
delivery; external delivery and acknowledgement are not atomic with this
transaction. Managed dispatch, commit-ordered CDC cursors, and external
exactly-once delivery are outside this preview implementation.

## Protocol AtomicBatch and ingestion

AtomicBatch executes 1..1000 operations under one statement rollback boundary.
It accepts Insert, Put, Delete, Cas, PatchJson, Sql, and Call operations. Nested
batches, transaction controls, and native Scan are rejected; SQL reads may be
included, with their results discarded. A false CAS is a successful conditional
no-op and does not abort other operations. Use individual operations on an
explicit transaction when the caller needs to inspect results and decide
whether to roll back.

The preview Rust SDK returns `Result<Option<CommitReceipt>>` from `atomic_batch`.
`Some(receipt)` means mutations committed; inspect `receipt.durable` for their
persistence policy. `None` means the batch succeeded without writes and has no
receipt to replay. Such a no-write request may be evaluated again on retry.
This replaces the older SDK behavior that incorrectly classified an ordinary
no-write response as a protocol error. Wire framing/version did not change.

Use the same request ID and identical payload to retry a receipt-bearing batch.
Receipt replay is checked before execution and again when a concurrent peer
may have committed while this request was executing. Conflicting payloads
under the same committed request ID return RequestMismatch. For an explicit
transaction, submit AtomicBatch through `execute(Some(transaction), ...)`;
publication and the receipt happen at Commit. After a batch error, roll back
the transaction or return to a previously recorded savepoint before continuing.

Ingestion commits each nonempty chunk separately. A failed chunk leaves its
start offset uncommitted; completed chunks and receipts remain. Reconnect with
the same ingestion ID/input/start offset to reconcile and replay completed
chunks, then resume the tail. Cancellation between chunks preserves completed
progress. Offset overflow and rows larger than the 8 MiB SDK buffer bound are
rejected before submission. Chunk success always requires a commit receipt.
