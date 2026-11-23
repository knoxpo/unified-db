# Database core contracts and implementation boundaries

The database core (`db-core`, imported as `db_core`) is the shared Rust engine
for data, authorization, transactions, and persistence. It runs in the database
process. All access adapters use this core.

The crate was previously named `db-kernel`. Rust callers must update their
dependency and imports. Procedural SQL uses `LANGUAGE CORE_SQL`; the previous
`LANGUAGE KERNEL_SQL` spelling remains accepted for existing routine sources.
The rename preserves database formats and transaction semantics.

## Authority and publication

Every record and edge has one canonical identity. SQL, KV, graph, JSON, search,
routines, triggers, batches, and imports use the same transaction, policy, and
mutation pipeline. An index derives entries; it cannot commit independently.
Canonical changes and all mandatory derived entries publish through one root.

A snapshot pins immutable canonical and index views together. The transaction's
private working view supplies read-your-writes. Serializable validation must include
missing keys, ranges and gaps, unique claims, reverse references, policies,
routine reads, graph absence, and search candidate/ranking changes. Returned
rows alone do not constitute a complete read footprint.

Read transactions, statement captures and savepoints pin the same immutable
state root. A mutable working-state access detaches through copy-on-write, so
rollback can restore the exact earlier root while retaining the existing read
footprints and provenance/control behavior. Ordinary record replacement removes
the old row's derived references and adds the new row's references in the same
private state; publication patches the latest root after conflict validation.
Schema changes, recovery and expiration retain their full rebuild paths.
State detachment and publication share persistent ordered maps for records,
access entries, table versions and receipts. Access buckets use persistent
ordered sets, so a common text term does not require copying every posting.
Audit history uses a shared persistent vector. Ordinary writes copy changed
tree paths; unchanged metadata containers remain shared until an explicit
metadata edit detaches them. Constraints, admission accounting and retention
still perform scans. WAL and snapshot formats encode the same logical maps and
arrays; two-build checkpoint/WAL probes verify compatibility. See
[write sharing measurements](write-sharing.md).

Durable commit follows normalized batch persistence and successful flush. An
uncertain persistence result is `CommitUnknown`, not a known abort. Replay
applies recorded mutations and receipts; it never reruns user triggers or
analyzers. Corruption fails closed instead of silently dropping committed data.

## Memory policy and provenance

`MEMORY_ONLY` uses the same logical types, indexes, policies, and isolation as
durable collections. It has no database-controlled persistent payload path.
Restart loses contents, indexes, cursors, and volatile receipts. Catalog
definitions may persist. Mixed durable/volatile writes in one transaction fail,
including indirect trigger and routine writes. Mixed reads remain allowed.

Provenance is separate from authorization. Persistence-safe origin does not
mean a value is publicly visible. Core-owned labels cover:

- Values, keys, parameters, locals, JSON paths, `OLD` and `NEW`.
- Membership, ordering, selected targets, aggregates and ranking scores.
- Missing keys, empty scans, false existence checks, empty traversals, and zero
  loop iterations.
- Control flow, success/error, early return, nested calls, and exceptions.

Derived expressions union their sources' labels. Volatile-dependent conditions
taint subsequent control inside the current statement or call. Savepoint
rollback and exception handling cannot erase influential labels. Retained
server bindings preserve labels across statements. A fresh independent client
statement does not inherit a blanket prohibition solely from an earlier read.

A durable sink rejects volatile values, volatile-selected keys or writes, and
volatile control unless the explicitly authorized copy boundary declassifies
that precise exported row. Persistence accepts normalized durable batches,
never a serialized transaction object containing reads, locals, or results.

Logs, audit, receipts, errors, spill, caches, backup, and telemetry are sinks too.
Durable receipts store minimal durable outcome metadata and must not encode
volatile results, read footprints, or volatile-derived outcome details.

The database cannot track application-mediated information flow. A client may
read a volatile value or absence and later choose to submit a durable write.
The trusted host and external recipients are outside this provenance boundary.
No constant-time or end-to-end information-flow noninterference is claimed.

## Explicit copy

The privileged copy operation requires source read, destination write, and
separate volatile-export permission. A general administrator role does not
implicitly remove provenance. Source and existing durable destination share a
tenant and compatible schema. Only the copy boundary can declassify exported
data and membership; destination triggers do not inherit that permission.

Copy uses a bounded source snapshot and independent insert-only durable chunk
transactions. Destination schema, policies, constraints, triggers, and indexes
still apply. Completed chunks remain committed after cancellation or later
failure. Restart or source lease expiry ends continuation of the old copy.
Audit stores approved operation metadata without copied payloads.

## Security and query boundaries

Client certificates map to server-controlled principal and tenant identities.
Default-deny object, row, field, and JSON-path checks apply before observable
ranking, counts, joins, ordering, graph paths, and serialization. Plans and
caches cannot cross security scopes. Revocation affects future statements,
result chunks, and commit authorization.

Tenant-wide search statistics are safe only when the caller can read the full
declared corpus and fields. Otherwise compute exact statistics over the
authorized snapshot subset or return a bounded-work error. Never return a
truncated candidate set as exact top-K. Ties use deterministic primary-key
order. Schema and analyzer versions are immutable and rebuild into new index
generations. Stored search settings are query-time: changing them never touches
postings. Ranking rules read only a hit's own indexed terms and columns the
caller may read, never corpus statistics, and rank every match rather than a
truncated candidate set. A search field read through one foreign key keeps
its postings in the indexed row's derived state: a write to a related row
rewrites those rows in the same commit, so replay still copies stored postings
and never re-derives them, and the integrity check derives them again from the
current related rows.

## Formats and compatibility

Wire, catalog, records, indexes, WAL, and run files have separate explicit
versions. They use bounded portable encodings, not Rust native struct layout.
Unknown required flags and unsupported major versions fail safely. Preview
formats remain experimental; a version numbered one does not imply stable
cross-release compatibility. Keep keys outside the data and backup directories.

Replication, sharding, online schema/index migration, PITR, a managed outbox
dispatcher, CDC, vector/spatial search, native plugins, and broad protocol
compatibility are outside G1 unless separately implemented and verified.
