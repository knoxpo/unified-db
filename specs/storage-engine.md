# Storage engine: operational data larger than memory

Status: design, not implemented. No number in this document is measured. Targets
are goals to check against `scale_probe` and the benchmark profiles before any claim.

## Goal

Run the same database core over operational data far larger than memory: many
tenants, billions of records, terabytes per node, with startup time that does not
grow with database size.

Analytics is out of scope. Large scans, column storage and dashboards over billions
of rows need a different engine; export to a columnar format is the supported path.

## Why the current engine cannot grow into this

The engine is correct but is built around the whole database being one value in memory.

| Today | Where | Consequence at scale |
|---|---|---|
| All records, indexes and postings are one `imbl` tree in `State` | `engine.rs`, `shared_state.rs` (`Records`, `Access`) | Data size is bounded by RAM; `Limits::instance_bytes` defaults to 256 MiB |
| Derived entries (`access`, `text_stats`, `totals`) are `#[serde(skip)]` and rebuilt at open | `State`, `build_access` | Open time grows with data; a terabyte cannot be re-derived at every start |
| Checkpoint writes the whole durable state as one JSON document | `state_snapshot`, `checkpoint_with` | Each checkpoint rewrites everything; snapshots are capped at 16 GiB (`MAX_SNAPSHOT_BYTES`) |
| Records are keyed by hex text identities (`Arc<str>`) | `record_key`, `Identity` | About twice the key bytes, plus string compares on every lookup |
| Open rewrites the whole recovered WAL into a new file | `Store::open_with_checkpoint` (marked as a shortcut) | Startup I/O grows with the log |
| A scan collects the table into a `Vec` and fails past 100,000 rows | `scan_inner`, `Limits::rows` | Large tables cannot be read without an index |
| Any range, scan, index or search read fences the whole table | `read_tables`, `reads_conflict` | One write to a large table aborts every reader of it |

None of these is a tuning problem. The record store has to become an on-disk ordered
store, and derived entries have to be persisted with the records they derive from.

## What must not change

Every phase keeps these. Each has, or gets, a test that would fail if it broke.

1. **One core, one commit boundary.** Records, every index entry, postings, receipts and
   audit for a commit are published in one atomic step, visible to snapshots taken after
   it and never before. Adapters still go only through the core.
2. **Durable success follows stable storage.** A commit is acknowledged only after its
   log record is synced. An ambiguous I/O result is `CommitUnknown` and stops writes.
   Background work (flush, compaction) that hits ambiguous I/O stops writes too; it never
   retries silently over a failed sync.
3. **Serializable isolation.** Missing keys, ranges, gaps, unique claims, reverse
   references, policies and search candidates stay in the read footprint.
4. **Memory-only contents never reach a file.** Memory-only tables live in a structure
   the flush and compaction code cannot reach, not behind a flag in a shared one.
5. **Encryption at rest.** Every byte of a data file, including keys and block indexes,
   is authenticated and encrypted, as WAL and snapshot frames are today.
6. **Portable bounded formats.** Every file has a magic, a version and bounded record
   sizes; unknown required flags fail closed; corruption never silently drops data.
7. **Replay applies, never reruns.** Recovery applies recorded mutations and derived
   entries; it never reruns triggers or analyzers.
8. **Work is charged.** Every block read, entry visited and value decoded is charged, so
   budgets and deadlines still bound a request.

## Decision: build a small LSM tree, or adopt an engine

The core needs a narrow interface: an ordered key-value store with point and range
reads at a pinned sequence, an atomic write batch, and a sync that reports failure
honestly.

| Option | For | Against |
|---|---|---|
| Adopt a Rust embedded engine (LSM or B-tree) | Months saved on compaction, block cache and file management | Must meet invariants 2, 5 and 6: fsync errors surfaced rather than retried, keys encrypted inside blocks, a documented stable format. Encrypting values above the engine leaves keys (tenant, primary key) in plaintext order, which breaks invariant 5 |
| Adopt RocksDB through FFI | The most mature option | A C++ dependency against the Rust-only rule; history of fsync-error handling must be checked; large build |
| Build a minimal LSM in `db-core` | Most pieces already exist: encrypted frames, manifest install, WAL, `UDBSST01` run files, fault points, an `imbl` working state that can serve as the memtable | Compaction and recovery bugs are the classic failure; must be covered by the fault harness from day one |

**Recommendation: build, after a two-week spike that tries to disqualify it.** The
encryption and honest-sync rules rule out most engines as they ship, and about half
of an LSM is already in `storage.rs`. The spike takes the strongest Rust engine
candidate and checks it against invariants 2, 5 and 6. If one passes all three, adopt
it and skip phases 2 and 4 below.

## Layout

### Keys

One binary, order-preserving key space with a one-byte keyspace tag in front:

```
records     0x01 | table id (u64 BE) | tenant | primary key      -> row
ordered     0x02 | table id | index id | tenant | index key | pk -> ()
json path   0x03 | table id | index id | tenant | path value | pk -> ()
adjacency   0x04 | edge table id | tenant | endpoint | edge pk   -> ()
postings    0x05 | table id | index id | tenant | term | pk      -> impact (count, length)
text stats  0x06 | table id | index id | tenant | field          -> (documents, total length)
receipts    0x07 | receipt scope                                 -> receipt
audit       0x08 | sequence                                      -> event
catalog     0x09 | object name                                   -> definition
```

Values inside each segment of the key use the existing `encode_values` order-preserving
encoding, without the hex step. Every stored version carries its commit sequence:
`key | !sequence` (inverted, so the newest version sorts first).

### Components

```
                commit (group)            reads at sequence S
                     |                           |
   +-----------------v----------+      +---------v-----------+
   | WAL (encrypted, segmented) |      | merged iterator     |
   +-----------------+----------+      |  memtable           |
                     | after sync      |  immutable memtables|
   +-----------------v----------+      |  runs L0..Ln        |
   | memtable (imbl, versioned) |----->|  block cache        |
   +-----------------+----------+      +---------------------+
                     | flush (background, outside the commit lock)
   +-----------------v----------+
   | sorted runs (UDBSST02):    |
   |  encrypted blocks, block   |
   |  index, bloom filter       |
   +-----------------+----------+
                     | compaction (background, budgeted)
                     v
          manifest (CURRENT): the run set, installed atomically
```

- **Memtable.** The current `imbl::OrdMap` working state, holding versioned entries for
  all keyspaces. Transactions keep a private write set over a pinned snapshot exactly as
  today; publication inserts into the memtable after the batch syncs.
- **Sorted runs.** Immutable files of encrypted blocks (about 16 to 64 KiB), a block
  index, a bloom filter per run for point lookups, and min/max key and sequence in the
  footer. The format is `UDBSST02`, separate from the snapshot runs that exist today.
- **Manifest.** The existing `CURRENT` install, extended to list runs per level. A run
  becomes visible only through a manifest install; files the manifest does not list
  are garbage.
- **Block cache.** A bounded RAM budget for decrypted blocks. `instance_bytes` is split
  into `cache_bytes`, `memtable_bytes` and `memory_only_bytes`.
- **Memory-only tables.** Their own in-memory map, never placed in the memtable, never
  logged. Reads merge it in by table; writes to it never touch the WAL or a run.

### Snapshots and old versions

A snapshot is a sequence number plus references to the memtables and run set of that
moment. The oldest pinned sequence, already tracked through `snapshots`, becomes the
garbage-collection horizon: compaction drops a version only when a newer one exists at
or below the horizon. Long readers are bounded by the existing transaction time limit,
so the horizon cannot stall forever.

### Derived entries are persisted

Index entries, postings and text statistics are written in the same WAL record and the
same memtable batch as the record change that produced them. That replaces the rule
"derived, rebuilt at open" with "derived at write, replayed, never re-derived at open".
`check_integrity` keeps a full re-derivation and compares it with what is stored, as it
does for postings today.

Index creation stays a blocking build in its own transaction. Online builds remain out
of scope.

## Commit and conflict detection

Group commit stays as it is: validate under the commit lock, append the batch, sync
outside the lock, publish after the sync.

Validation can no longer compare a transaction's reads against one in-memory map. It
uses a **recent-writes window**: for each commit since the oldest active snapshot, the
set of keys and key ranges it wrote, kept in memory. A transaction conflicts if any
commit after its snapshot wrote a key it read or a key inside a range it read.

- Point reads record keys. Scans, index ranges, search candidates and absence checks
  record **key ranges**, not tables. This replaces `read_tables` as the default and
  removes whole-table aborts.
- A range footprint larger than its byte budget is widened to its table, as `read_record`
  does today, so footprints stay bounded.
- The window is bounded in bytes. A transaction whose snapshot has fallen out of it
  aborts with `Conflict`. Its retry starts from a fresh snapshot.

## Background work

- **Flush.** A full memtable becomes immutable, a new one takes writes, and a background
  thread writes the immutable one as a level-0 run, syncs it, installs the manifest, and
  then lets the WAL segments it covered be deleted. No commit waits for it unless
  memtables reach their budget, which applies backpressure as `Busy`.
- **Compaction.** Leveled compaction is the starting point, because point reads dominate
  operational load. It uses an I/O budget, drops versions below the horizon, and drops
  expired receipts and audit events. That replaces today's in-state retention, and with
  it the rule that a full audit history refuses commits.
- **WAL segments.** The log becomes a sequence of segment files with a nonce namespace
  each, so open no longer rewrites the log. A segment is deleted only after a manifest
  that covers its last sequence is installed.

## Recovery and startup

1. Read and authenticate `CURRENT`.
2. Open the listed runs lazily: footers and block indexes only.
3. Replay WAL segments after the manifest's covered sequence into a memtable.
4. Load the catalog keyspace into memory. It is small and needed for every request.

Startup cost is then proportional to the unflushed log and the number of runs, not to
data size. Target: under 10 seconds for a 1 TB database (estimate).

## Encryption and keys

Every run block, block index and bloom filter is framed with XChaCha20-Poly1305 under
the run's file id, as WAL and snapshot frames are today. Each run records the id of
the key that wrote it. Key rotation writes new runs under the new key and retires old
runs through compaction; the old key is needed until the last run under it is gone.
That replaces today's rotation, which rewrites the whole snapshot.

## Backup

Runs are immutable, so a backup is the manifest, the runs it lists and the WAL segments
after it. An incremental backup copies only runs it does not have yet. Restore verifies
every block's authentication tag before the restored database opens.

## Object storage (later phase)

Runs are immutable files, which suits S3. Cold runs move to object storage with a local
disk cache; the manifest records where each run lives. The WAL stays on local disk, so
acknowledgment latency is unchanged.

A mode that acknowledges only after the WAL reaches object storage is a separate, named
durability mode. It is slower per commit and keeps group commit's throughput, as
discussed during review. It is not the default.

## Effects on the layers above

- **Execution.** `scan`, `range` and index reads return iterators instead of collected
  `Vec`s. The 100,000-row `rows` limit becomes a work budget on rows visited rather than
  a refusal to scan. The SQL executor's materialize-then-sort paths need streaming and
  external sort to benefit; that is tracked with the planner work, not here.
- **Statistics.** Flush and compaction record per-run row counts and key-prefix samples,
  so a planner has statistics without a separate scan.
- **Search.** Postings move to keyspace `0x05` first. The sealed integer-document
  segments in `search-index.md` later become their own run type inside the same manifest.
- **Replication (later).** A WAL record is already a normalized, self-contained batch;
  it is the natural unit to ship. Nothing in this design depends on replication.

## Targets (goals, not measurements)

| Measure | Target |
|---|---|
| Data per node | 1 TB on local SSD, 1 billion records |
| RAM | 8 to 64 GB, independent of data size |
| Point read, cache hit | Within 1.5 times today's in-memory read |
| Point read, cache miss | One block read (one SSD read) |
| Durable commit | No worse than today's group commit |
| Startup | Under 10 s at 1 TB |
| Write amplification | Under 15 with leveled compaction |

## Phases

| Phase | Work | Done when |
|---|---|---|
| 0 | Spike: test the strongest Rust engine candidate against invariants 2, 5, 6; decide build or adopt | Written decision with evidence |
| 1 | Binary keys and keyspaces; derived entries written to WAL and snapshot; still fully in memory | All tests pass; reopen does not re-derive; format version bumped |
| 2 | Versioned memtable, encrypted runs, manifest levels, flush, lazy open, block cache, segmented WAL | Database larger than `cache_bytes` passes the model test and reopens in bounded time |
| 3 | Recent-writes window and key-range footprints replace table fences | Histories with range reads and 3 or more transactions pass |
| 4 | Compaction, version collection, receipt and audit expiry by compaction | Write amplification and space measured at 10M and 100M records |
| 5 | Streaming reads through the core API; work budgets on rows visited | Unindexed query over a 10M-row table finishes within its budget or fails on it, never on a row cap |
| 6 | Search segments as runs (with `search-index.md`) | Same results as `search_reference` at 10M documents |
| 7 | Object storage tier | Cold-run reads and restore from a bucket pass the fault suite |

Phase 1 can merge on its own: it changes formats and recovery but not the data model,
and every later phase depends on it.

## Tests

The point of each test is an invariant, not an example.

- **Model test.** Random puts, deletes, range reads and snapshot reads against a
  `BTreeMap` oracle, with flush, compaction and reopen forced at random points.
- **Fault layer below the store.** A file-system shim that drops unsynced writes, tears
  the last sector, and fails sync and rename. Crash at every new point: during flush,
  between run sync and manifest install, during compaction, during WAL segment deletion.
  After every reopen, every acknowledged commit is present and no unacknowledged one is
  partly visible.
- **Serializability histories.** The existing independent checker extended to 3 or more
  transactions, range reads, absence checks and real threads.
- **Memory-only canary.** Write marked values to memory-only tables, force flushes,
  compactions and backups, and search every file for them.
- **Integrity.** `check_integrity` re-derives every index entry and posting and compares
  it with stored entries after random workloads.
- **Scale probe.** `scale_probe` at 1M, 10M and 100M records: latency, startup time, RSS,
  bytes written per byte committed.

## Risks

- **Size of the change.** This replaces the core's data structure. Phase 1 keeps the rest
  of the system working while formats change; phases 2 to 4 are where most risk sits.
- **Compaction correctness.** Version collection that is wrong at the horizon loses data
  or shows it to the wrong snapshot. The model test and fault layer must exist before
  compaction does.
- **Conflict window.** Too small aborts long transactions; too large uses memory. It
  needs a budget and a measured abort rate.
- **Encryption cost.** Decrypting each block on a cache miss adds CPU per read. Measure it
  in phase 2 before deciding block size.

## Open decisions

1. Build or adopt: settled by phase 0.
2. Target node size and RAM ratio, which set block size, cache and memtable defaults.
3. Whether to offer an acknowledgment-in-object-storage mode at all.

## Not doing

Column storage or analytics execution; sharding or replication; online index builds;
online schema change beyond what exists; a B-tree engine alongside the LSM.
