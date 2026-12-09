# Unified DB

An experimental Rust database with one canonical record model, serializable transactions, native relational/KV/JSON/graph/text access, and an encrypted recovery log. The workspace includes a mutual-TLS server, Rust client, administration CLI, SQL/procedural compiler, and independent verification harness.

This is a private-preview implementation under validation. **G1 release approval remains open.** Native Linux x86_64/SSD qualification, the opt-in 10 GiB restore, a sustained fuzzing campaign, independent runtime/security review, license metadata review, release signing, and approval of the supported operational envelope have not been completed. Formats are experimental and have no promised upgrade compatibility.

## Build and check

Rust 1.93 or newer is required; development checks used Rust 1.93.1. Linux CI pins 1.93.1. Dependencies are pinned in `Cargo.lock`.

```sh
cargo build --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The tests use temporary databases and generate temporary TLS certificates with OpenSSL. Server tests need permission to bind localhost sockets. The simulator includes 1,700 seeded histories across 17 mutation paths and wider 3-to-8-transaction histories with range reads (interleaved and on real threads), all checked against independent serial executions; 1,000 fault-injected storage crash/reopen cycles; a crash model on a simulated disk that loses unsynced bytes and directory entries and tears sectors, run single-threaded, with checkpoints the engine writes on a background thread while commits continue, and through concurrent group commit; a lossy-relay stress test of client retry; and deterministic parser/frame/schema fuzz smoke cases. These are not substitutes for device power-loss testing or a sustained fuzzing campaign.

Run a complete synthetic catalog workflow without configuring a server:

```sh
cargo run -p db-sql --example catalog --locked
```

## Start locally

From this checkout, one command initializes a private local database, starts the
server, and opens its connected Rust terminal interface:

```sh
cargo run --release --locked -p db-admin
```

For a short command available from any directory, install the local CLI once:

```sh
cargo install --path crates/db-admin --bin unified-db --locked
unified-db
```

First use generates an independent encryption key, a local certificate authority,
server/client certificates, and matching configs in `~/.unified-db`. No manual
certificate setup or OpenSSL executable is required for this local workflow.
The listener is `127.0.0.1:6432` and still requires mutual TLS. The interface
connects automatically; press **2**, then **Enter** to run its initial `SELECT 1;`
query. Press **e** to edit SQL, **Ctrl-G** to apply it, and **Enter** to execute.
Quitting the interface leaves the server running.

For a background server and queries from your terminal:

```sh
unified-db start
unified-db status
unified-db sql "CREATE TABLE notes (id TEXT PRIMARY KEY, body TEXT NOT NULL)"
unified-db sql "INSERT INTO notes VALUES ('one', 'hello')"
unified-db sql "SELECT * FROM notes"
unified-db ui
unified-db stop
```

Every command has its own help page, and the shell can complete commands and flags:

```sh
unified-db --help
unified-db help schema push        # same as: unified-db schema push --help
unified-db completions zsh > "${fpath[1]}/_unified-db"   # or bash, fish
```

A wrong command line (unknown command, bad flag) exits 2 and names the nearest
command; a command that ran and failed exits 1.

`init` creates the profile without starting it. `start` reuses an existing ready instance. `stop` waits for graceful shutdown;
`restart` stops and starts it, preserving durable rows. Memory-only rows have
their normal restart semantics. `status` verifies the authenticated native
connection. `sql` does not automatically replay failed statements; retain its
printed request ID if a write response is lost.

The profile path is stable across working directories. Set `UNIFIED_DB_HOME` or
pass `--home DIR` to select another database. To avoid a busy port when creating
a new profile, use `unified-db --home ./test-db --port 7432 start`. An existing
profile keeps its saved port and encryption key. Configs and the metadata-only
server log are under the profile directory (`client.json`, `server.json`, and
`logs/server.log`). Editing server settings requires a restart; if changing the
listen address, update the connection address too. Existing manual profiles,
including `data/local-dev`, can be selected explicitly with `--home` and are
never replaced. Servers started outside the lifecycle command must be stopped
through their original terminal or service manager.

This local lifecycle currently supports macOS and Linux. It uses the existing
server and database core; there is one database model and commit boundary.

## Schema file and typed client

Describe collections, relations, graph edges and indexes in one file, make the
database match it, and generate a typed Rust client:

```prisma
model User {
  id    Uuid   @id @default(uuid())
  email Text   @unique
  posts Post[]
}

model Post {
  id       Int  @id
  authorId Uuid
  title    Text
  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)
}
```

```sh
unified-db schema diff schema.udb      # what would change; runs and rolls back
unified-db schema push schema.udb      # one transaction; refuses data loss without a flag
unified-db schema pull pulled.udb      # write a new schema file from a live database
unified-db generate schema.udb --out src
```

```rust
let mut db = unified_db::UnifiedDb::connect(&client_config)?;
let ann = db.user().create(user::Create::new("ann@example.com".into()).create_posts(vec![post::Create::new(1, "Hello".into())]))?;
let authors = db.user().find_many(find().filter(user::posts().some(post::title().contains("Hello"))).include(user::posts().include()))?;
```

The client sends parameterized SQL and native operations over the ordinary protocol;
core authorization, constraints and index maintenance apply unchanged. Limits that
matter: `@default` values are applied by generated clients because the catalog stores
no column defaults; a field type change converts no values; there is no migration
history. `generate --lang typescript` writes the same client for TypeScript, together with
its runtime ([clients/typescript](clients/typescript) is the source), which is written once
into the project and is then the project's own code: nothing to install. It speaks the
protocol itself (Node 22.18 or later; one connection, no pool); Go is not built.
`generate --emit-ir` writes the language-neutral schema model every generator
consumes. See the
[schema language, commands and client API](specs/schema-language.md) and the
[wire protocol description](specs/wire-protocol.md).

Editor support for schema files (VS Code and Zed: highlighting, completion, diagnostics,
formatting) is in [editors/](editors/README.md); it runs `unified-db schema lsp`.

## Web Studio

For Alpine/distroless database images and a separately hosted Studio with private user accounts and browser-uploaded mTLS credentials, see [container builds and hosted Studio](docker/README.md).

With Bun installed, launch the React data explorer and local database together:

```sh
cargo run -p db-admin --bin unified-db -- studio
```

After installing `unified-db`, use `unified-db studio`. Studio installs its pinned
web dependencies on first use and opens a private session on `127.0.0.1:5555`.
Switch saved server connections, create databases and namespaces, browse and
edit typed records, manage schema/indexes/access, and use highlighted SQL consoles
with local drafts and query history. All operations use the Rust
SDK and normal core authorization. Studio retains exact numeric values and
provides request receipt lookup without automatically replaying writes.

Use `--web-port PORT` or `--no-open` to customize launch. For an already configured
server, run `cargo run -p db-admin -- studio --client data/local-dev/client.json`.
Older running servers need a rebuild and graceful restart to support catalog
discovery. See [Studio setup, workflows, and limits](studio/README.md).

## Manual server configuration

Build the three executables, generate a separate encryption key, configure a server certificate/client CA and certificate-to-principal mappings, then start the server. There is no plaintext listener.

```sh
cargo build --release -p db-server -p db-admin --locked
target/release/db-admin keygen /existing/private-directory/database.key
target/release/db-server /path/to/server.json
```

Use the exact configuration and certificate instructions in [server documentation](crates/db-server/README.md). [Client documentation](crates/db-client/README.md) covers native transactions, cancellation, and chunked ingestion. [Administration documentation](crates/db-admin/README.md) covers SQL, integrity checks, backups, isolated restores, and key rotation.

`db-admin tui` also starts/opens the default managed local profile. To connect to
an explicitly configured server, pass `db-admin tui --client /path/to/client.json
--server /path/to/server.json`. It provides server status, a SQL console,
connection settings, and a server configuration editor through the Rust SDK.
See the [terminal workbench controls](crates/db-admin/README.md#terminal-workbench).
The database core (`db-core`), native server, SDK, terminal UI, and database tooling remain in Rust.
The optional Studio web host and client use Bun/TypeScript and React; its database
adapter remains Rust. The TypeScript client runtime and adapters in `clients/typescript`,
which generated clients copy, are necessarily TypeScript; their generator is Rust. Shell scripts orchestrate build and validation tools.

Only the trusted host constructs identities. Ordinary sessions are default-deny and receive explicit table/routine grants. Tenant identity comes from the server's certificate mapping. Row policies, field/path denial, constraints, triggers, indexes, and provenance apply in the core across adapters. Filtered write policies and otherwise hidden constraint probes require explicit `constraint_probe` authority.

## Contracts and limits

- S3-compatible file fields upload before database publication and fall back to inline bytes when unbound. Configure them in Studio's Storage workspace or the Rust terminal; see [file storage setup and guarantees](specs/object-storage.md). Remote files need separate backup retention. Native SDK/server protocol version is now 3; rebuild SDK, server and Studio bridge together.
- Durable success follows log synchronization and atomic publication. Ambiguous persistence stops safe service; reconcile the request receipt after recovery.
- Read transactions, statements and savepoints share an immutable state root. Ordinary row writes and publication share persistent maps/posting sets and copy affected tree paths; unchanged metadata stays shared. Schema/policy edits may still copy metadata containers. Point reads, primary-key range reads, table scans, and ordered-index lookups and ranges are checked at commit by record, key range or index-entry range (per tenant) against a 16 MiB window of recently written records and the index entries they left or joined, so a write elsewhere in a table no longer aborts them; a catalog change, a snapshot older than the window, or a footprint past the transaction budget falls back to a conflict. Foreign-key, search and graph reads keep conservative whole-collection fences; false conflicts are expected, so start a new transaction to retry. See [write sharing measurements](specs/write-sharing.md) and the [earlier transaction overhead measurements](specs/transaction-overhead.md).
- Memory-only rows and indexes disappear on restart. Mixed durable/volatile writes fail. Data and control provenance block database-managed volatile persistence; independent client statements remain independent.
- Explicit volatile export requires source read, destination write, and a separate export grant, even for administrators. Copy is insert-only and chunk-atomic. Completed chunks survive cancellation; the whole copy is not atomic or restart-resumable.
- Foreign keys and graph endpoints restrict deletes by default; `ON DELETE CASCADE` and, for nullable foreign keys, `SET NULL` are explicit. Each affected row passes the same policies, triggers and budgets as a direct statement, and a cascade never skips a row the session may not delete. Updates of a referenced key are always restricted.
- Hidden fields cannot be targeted by guessing their existing value. Full replacement of restricted records fails. `patch_json` supports authorized sibling-path updates while preserving hidden paths. Restricted array positions become `null` in read projections so masking does not shift other restricted indices.
- Durable request receipts default to 24 hours and are stored in the on-disk runs with the records, not in memory. An expired identifier returns uncertainty (`ReceiptExpired`) for at least `limits.receipt_expired_horizon_seconds` (7 days) after it expires: a merge reduces the receipt to a small marker (a 128-bit digest of the request scope and its expiry time), and drops the marker once the horizon has passed. After that the identifier is forgotten and reads as new, so a retry older than retention plus horizon may be applied again. Markers cost disk in proportion to durable commits within the horizon, and are reclaimed only when a merge reaches their run. A new identifier is never refused because of expired ones. Volatile receipts are not restart-safe. Identifiers that expired before this format are forgotten.
- The audit trail is its own encrypted log under `<database>/audit`, never part of the database state or memory budget. Each database has an audit policy: `security` (the default) records logins, coalesced authentication failures, grants and roles, schema and routine changes, backup, restore, checkpoint, key rotation and volatile export; `all_commits` also records every commit, memory-only ones included, at the cost of a second sync per batch. Events are kept for `limits.audit_retention_seconds` (24 hours) and within `limits.audit_bytes` (32 MiB); past either bound the oldest are dropped. No commit is ever refused for audit capacity. An event is synced with the commit it describes, so an acknowledged commit always has its event; an audit write or sync of unknown outcome leaves the commit unknown and stops writes. Rotating the database key does not re-encrypt the audit log: its key is held inside the encrypted state.
- Failed TLS handshakes and unmapped certificates are counted per source network (IPv4 /16, IPv6 /32) and audited as one `authentication_failures` event per network per minute, so a peer that cannot authenticate cannot drive durable writes. A source address (an IPv6 /64) with 256 failures in the current minute has its new connections closed before any TLS work until the minute ends; neighbours in its network are not affected. The table is bounded; when full it drops the source with the fewest failures.
- Defaults include 16 MiB frames, 64 MiB staged/query work, 1 MiB JSON documents, bounded execution/leases, and one memory budget, `Limits::memory_bytes`, which defaults to 40 % of physical memory or the cgroup limit, whichever is less (40 % of 1 GiB where neither can be read, as on macOS). Half goes to the block cache, 1/25 to the partition cache, 1/12 to each in-memory layer that starts a checkpoint, and the rest is the estimated admission budget for in-memory data. A budget sized from the device caps each database at a 256 MiB admission budget and 32 MiB layers, the defaults before the budget, since every hosted database gets its own limits; a set `memory_bytes` is not capped. The admission budget covers in-memory data (changes not yet in a run, their index entries, memory-only rows and search postings; rows and index entries in runs on disk do not count), which `Limits::instance_bytes` overrides. These limits are configurable and do not claim a hard process-RSS ceiling. Copy source materialization is bounded by the query budget and 1,000 chunks.
- Durable records live in encrypted sorted runs on disk (at most 20, newest first) with the changes since the last checkpoint layered over them in memory; index entries (unique claims, ordered and JSON-path index keys, graph adjacency) live in the same runs as one key per entry and record, with the changes since layered over them the same way, and a run filter that also files each entry so a lookup skips runs without it. An open run keeps only a top-level index in memory, one key per partition of about 1 MiB of entries; partitions (block index and filter) are read on demand into a cache shared by every run (its share of the memory budget, 16 MiB at 400 MiB), so memory for runs does not grow with the data. Blocks a point lookup decodes stay in a second shared cache (half the memory budget); scans and merges read it but never fill it. Under a 1 GiB container limit with no swap, 3,000,000 and 10,000,000 indexed rows loaded at a 172 MB peak and read back at under 240 MB, with no OOM kill; with merges on their own thread the slowest commit took 2.3 s (29.7 s when checkpoints merged themselves), and with merges by tier about 4.5 bytes are written per byte kept (6.4 before; timings of that run are not comparable, the host was busy) ([evidence](specs/evidence/one-gib-container-2026-11-26/README.md); a VM on a laptop, not a Pi). Runs written before partitions (`UDBSST02`) still open and keep their whole index and filter in memory until a merge rewrites them; earlier binaries refuse the new runs. Search impacts of search-indexed tables and memory-only tables, with their entries, stay in memory; no key of a memory-only table reaches a run. A background checkpoint writes only the in-memory changes as a new run. Merges run on a thread of their own after a checkpoint is installed: a merge waits until four runs of like size (each within twice the largest before it) form a tier and takes the newest runs through it (or, with no tier full, enough to leave at most 15 runs), so a row is rewritten about log4(data / changes) times rather than at every checkpoint. Checkpoints go on while a merge is written, adding runs in front of the ones it merges and folding in only those; a checkpoint waits for a merge only if the run bound would otherwise be passed. A merged run is written under `merge/` and moved into `runs/` when it is installed. An admin checkpoint (synchronous) still merges by the same rule itself; a key rotation rewrites every run. Checkpoints run automatically once durable commits have logged 1/12 of the memory budget (32 MiB at most unless `memory_bytes` is set) or grown the in-memory changes and their index entries by as much estimate, whichever comes first; after 64 commits, a small database checkpoints earlier, at half its estimated size. They also run through the admin interface. An automatic checkpoint seals the log and starts a new one, then writes its run and snapshot on a background thread while commits go on; the next commit leader installs it, and only the changes made since stay in memory. Until then recovery replays both logs. Commits wait for it only once the new log or memory layer has grown to the trigger size, so a load runs at the pace of writing out its own changes, not at the pace of merges. An admin checkpoint, backup or key rotation first waits for a checkpoint and a merge in flight. The snapshot still rewrites the search statistics and totals whole; a schema change over runs re-derives index entries in memory before the next checkpoint writes them out.
- SQL uses bounded scans, exact primary-key and ordered-index equality lookups and ordered-index range reads for error-free conjunctions on a single table or on the first table of joins that are plain typed equalities, one lookup per value for an `IN` list on the primary key or an ordered index, and scalar equality hash joins with a nested-loop fallback; a single-column equality join can read the inner table by primary-key or ordered-index lookups for up to 256 distinct outer keys, or more while they number under a quarter of the inner table's rows. `LIMIT` without a filter stops a primary-key-ordered read early. INNER, LEFT, RIGHT table joins and CROSS joins are supported; there is no advanced cost optimizer. Unsupported syntax fails explicitly. Metadata identifiers use ASCII letters, digits, and underscores, up to 128 bytes; `__edge_id` is reserved for traversal results.
- Database-controlled volatile persistence is covered; host swap/dumps, application-mediated copying, timing channels, and a compromised administrator/OS are outside that claim. No strict no-disk deployment profile is certified.

See [operator matrix](specs/operator-matrix.md), [architecture](specs/architecture.md), [requirements](specs/requirements.md), and [operations](specs/operations.md) for supported behavior and remaining gates.

[Query optimization approach](specs/query-optimization.md) describes the implemented
execution improvements, algorithmic limits, and staged path to heavier workloads.

## Evidence

[Local development evidence](specs/evidence/local-development-2026-11-20/summary.json)
records the additional mutation histories, full-core recovery cycles, JSON
vectors, outbox/index lifecycle cases, and release benchmark. Thirty-minute fuzz passes found and fixed one SQL binder stack overflow; a
sustained campaign and dedicated security checks remain open; the full 10 GiB run still needs its
qualifying host.

[Linux validation](specs/linux-validation.md) records actual ARM64 and emulated x86_64 Linux software
checks and a 256 MiB restore through the shared reference-fixture machinery.
The full 10 GiB Linux x86_64 run remains blocked by the available host resources;
small runs and preflight checks do not pass that gate.

[Verification evidence](specs/evidence.md) records executed tests and unexecuted gates. [Benchmark methodology and raw samples](specs/benchmarks.md) cover KV, SQL, search, graph, and mixed workloads over three repeats. Small development samples establish that the measurement path works; they make no performance promise.

[Security audit evidence](specs/security-audit.md) records the Rustls advisory fixes, the exact lockfile/advisory database, and a clean dependency re-audit. `scripts/security-check.sh` reproduces the vulnerability check and generates six CycloneDX SBOMs under `target/security`. Dependency auditing does not certify the database runtime or resolve all license metadata warnings.

Replication, sharding, PITR, online schema/index builds, richer search analysis, and production SLOs remain later releases.
