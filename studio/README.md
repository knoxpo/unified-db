# Unified Studio

For a separate Docker-hosted instance with user accounts, private connections, and certificate uploads, see [hosted Studio](../docker/README.md#host-studio-behind-your-https-proxy). The local workflow below remains available.

A local Bun/React workbench over the experimental Rust core. The Rust bridge uses the normal mTLS SDK; Studio does not open database files or choose a certificate identity.

```sh
cargo run -p db-admin --bin unified-db -- studio
```

Bun is required (tested with 1.4.0). The command initializes a private local profile when needed, starts the database, installs pinned dependencies, builds the frontend, and opens the session URL. Use `--home DIR`, `--web-port PORT`, and `--no-open` for isolated profiles or terminal-only launch. For an existing local or remote server:

```sh
cargo run -p db-admin --bin db-admin -- studio --client /absolute/path/client.json
```

## Workspaces

The sidebar follows **connection → database → namespace → collection**. Each server starts with a `default` database; namespaces start with `public`. Administrators can create, rename, and delete named databases and namespaces. Renames and deletes require a token-bound dependency preview; concurrent changes invalidate it. Delete defaults to RESTRICT and requires the exact typed name; CASCADE explicitly lists affected objects. Built-in `default` and `public` remain protected. Database deletion retires its core and removes its logical name; encrypted store/key files and scoped lifecycle receipts are retained for offline recovery, so deletion does not reclaim disk space. Names may be reused with fresh stable physical identities. Namespace deletion uses normal atomic schema migrations; dependent grants are revoked rather than weakened. The original store remains the default database. Named stores live in a private sibling `DATABASE.databases/db-NAME/` registry, each with its own key, collections, grants, transactions, receipts, and persistence. Database and namespace creation use native operations; SQL also supports `CREATE SCHEMA`. SQL table names accept `namespace.table`; unqualified table names resolve strictly in the selected namespace. Cross-database SQL names are unsupported.

Overview is the initial administrator workspace; it shows one header and no selected collection. Data is the collection workbench. JSON is a column type with graphical object/list schema definitions; Relationships, Search, Indexes, and Logic are collection tabs. Columns, unique constraints, and foreign keys use tabular editors; type conversions remain explicit. Collection Logic follows typed routine references/calls and attached triggers, preserving the global logic workspace. Ordered/unique, JSON-path, and search indexes stay attached to canonical collections. Memory cache exposes the KV interface for memory-only collections; storage policy remains explicit. The viewport shell keeps headers and pagination fixed while data scrolls internally. Overview, Logic, Transactions, Access, and SQL complete the workbench. Administrator-only controls require both capability discovery and core authorization; the public catalog remains restricted.

- Connections: add, edit, test, remove, and select saved mTLS profiles. Successful tests discover authorized databases and namespaces. Searchable defaults filter these lists locally; choosing a database fetches its namespaces. Credential changes invalidate discovery, and saved defaults must match verified choices. Profiles store credential **paths**, never PEM contents, in a private revision-checked `studio-connections.json` beside the initial client configuration. Editing a profile retires its existing native connections after accepted requests finish. End open transactions before editing profiles. Context switching ends only that tab’s session; uncommitted work requires explicit confirmation.
- Records: typed create/edit forms, exact integers/decimals, SQL NULL separate from JSON null and missing fields. Partial updates preserve fields absent from the authorized projection. Key–Value adds lookup, bounded ranges, replacement, deletion, and version-checked compare-and-set.
- Memory cache: set/clear/inspect key TTL in milliseconds (maximum 365 days); zero deletes the key. Expiry publishes atomically at the next core snapshot and fences stale writers. Existing snapshots remain coherent. Expiring collections cannot have incoming/outgoing foreign keys, graph endpoints, or attached triggers. TTL records and deadlines never enter WAL, checkpoints, or backups.
- Collections: columns, composite keys, unique/foreign-key/check constraints, storage choice on creation, and graph endpoint definitions. The Relationships tab lists the foreign keys and graph edges that touch a collection and creates, edits or removes them in one dialog: a foreign key (on delete: restrict, cascade or set null) or a graph edge (restrict or cascade) on a new or existing collection. Setting endpoints on an existing collection checks every row first; removing them keeps the records. Updates of a referenced key are always restricted. Schema changes require a version-checked preview before apply. RESTRICT is the default; explicit CASCADE lists affected objects and revokes entire affected grants. Incompatible conversions require explicit server-compiled expressions over `value`. Matching dependent key conversions and replacement of affected full-row routines must be explicit. Storage conversion uses the existing authorized copy boundary.
- Indexes: inspect/create/edit/remove/rebuild ordered, unique, and JSON-path indexes; create and edit open in a dialog. The core cannot alter an index, so an edit removes it and creates the new definition as two requests; on failure Studio creates the original again and reports if that also fails. The Search tab fills the viewport: a list of the collection's search indices (create, duplicate under a free name, delete behind a confirmation), the selected index's settings, and a preview that searches that index, each scrolling on its own. An index can be duplicated to order the same text differently. Settings cover related data (text columns of the collection a foreign key references, or of the collections that reference this one, added as `alias.column` attributes), ordered searchable attributes with weights, stored facets, ranking rules with custom ranking, a default sort column and distinct, typo tolerance, language (analyzer, stop words, BM25), synonyms, typeahead prefix mode and term completions, display defaults and snippets, and maintenance. Ranking, facet, typo, typeahead and display changes save as a settings update that rebuilds nothing; searchable attributes, language and synonyms replace the index atomically and rebuild it, and the save bar says which will happen. The preview runs against saved settings and does not render engine snippets. Graph adjacency is automatic, separate from user-created indexes.
- Graph: bounded neighborhoods (8 hops, 200 nodes, 500 edges), visible truncation, node/edge inspection, and canonical record forms. Removing endpoint definitions under CASCADE preserves the collection's records.
- JSON: document/path edits, distinct path removal and JSON null, schema registration and versions, validation, schema migration, and path indexes.
- Logic: typed signatures, SQL bodies, native typed-definition editing, triggers, execution, and RESTRICT removal. Authored source is preserved. A structural migration marks mismatched source as stale; the current compiled definition remains lossless and stale source requires explicit review before recompilation. Legacy source-free definitions are never approximated as SQL.
- Transactions: one persistent native connection per browser tab, begin/savepoint/rollback/commit, cancellation, atomic batches, and receipt lookup. Model operations and SQL use the active transaction. Cancellation uses a separate control connection and requires explicit rollback afterwards. Mutation failures are never replayed automatically. Preserve the request ID and reconcile uncertain commits before retrying. Transaction receipt lookup is scoped to the selected database; server database-creation receipts use a separate administrator-only scope.
- Access: tenant-scoped roles, acyclic inheritance (maximum depth 16), memberships, direct and inherited grants, denied fields/paths, condition builders, effective-access inspection, and policy checking. A direct policy overrides inherited policies, including denial. Complete grants authorize writes and exports; privileges are not spliced across grants. Root authority and certificate identities remain host-controlled. Host marker version 2 keeps immutable physical paths, names, tombstones, and bounded lifecycle receipt history. Existing version 1 markers are copied, synced, and verified before atomic replacement; older binaries reject the new markers. Routines, triggers, and named JSON schemas are database-wide objects; table namespaces do not imply PostgreSQL-wide language compatibility.

The SQL editor provides syntax highlighting, multiple named consoles, and context-scoped browser-local drafts and history. SQL autocomplete suggests supported keywords and authorized catalog identifiers, including qualified namespace names. Use arrows, Enter/Tab, Escape, or Ctrl+Space. Cmd/Ctrl+Enter runs a statement. Completion does not run queries or inspect record contents.

## Resource measurements

Overview and the sidebar show the **database server**, including remote servers. Server sampling runs every second; visible browsers poll a shared monitoring connection/cache per active connection/database/namespace every two seconds and stop polling when hidden. Five minutes of browser history stay in memory only.

CPU, cores, process RSS, system RAM, server connections, selected-database transactions/admission limits, database/WAL/checkpoint apparent size, and filesystem capacity/free space use pinned `sysinfo 0.37.2`. Warming or unavailable measurements are explicit. Directory scans are bounded and cached for ten seconds. Estimates split canonical collection payloads by storage policy and mutually exclusive base/JSON/index/adjacency components; they are not allocator accounting. Shared process overhead remains outside collection estimates. Exact per-model CPU/RSS attribution is unavailable. Operation totals contain only family, count, errors, and elapsed microseconds; no query text, binds, or row contents.

## Sessions, formats, and recovery

Studio binds to `127.0.0.1`, checks Host/Origin, and requires its printed bearer URL. Keep that URL private. Database transport uses mTLS. Requests are bounded to 1 MiB and responses to 16 MiB. Each of 16 tabs may queue four requests; at most 16 monitoring contexts and four profile-management subprocesses are active; native leases, work limits, and transaction limits still apply. Idle tab connections expire after 65 seconds, dropping abandoned transactions. Protocol/transport failures poison the connection and preserve unknown-outcome semantics.

Metadata writes use format 3; databases with object-storage metadata use format 4. This binary reads formats 1 and 2 with default `public` namespaces; format 1 starts with empty role memberships. Native wire protocol is 2; rebuild the SDK, server, and bridge together. Studio requires capability protocol 4 and reports incompatible servers before submitting user mutations. Before opening a legacy database for upgraded writes, it creates a sibling `DATABASE.pre-studio-v3-ID` backup, opens it, and compares authenticated recovery data with the source. Failure prevents the upgrade. Older binaries reject the upgraded checkpoint/batch format. For rollback, stop the server, preserve the upgraded directory, restore that verified pre-upgrade backup to a separate destination, and run the matching previous binary and encryption key. Do not point an older binary at upgraded files. Backups contain durable data only; memory-only contents and browser telemetry history are excluded. Remote file bytes require separate bucket backup and retention; see [object-storage setup](../specs/object-storage.md).

SQL text, exact bind strings, console drafts, request IDs, status, and timing are saved in browser localStorage, scoped by connection/database/namespace. Limits are 200 history entries, 12 consoles per context, 32 contexts, and 4 MiB total. Quota failures retain drafts in memory and show an error; malformed saved data is preserved until explicitly replaced. Results and telemetry history are never saved. Loading history never executes it. Clearing history preserves console drafts. Browser data remains subject to normal browser/OS behavior. This database and its formats remain experimental.

## Validation

```sh
cd studio
bun install --frozen-lockfile
bun run check
bun run format:check
bun test
bun run build
```

HTTP tests require localhost socket permission. Restart Studio after source changes; the server builds assets in memory.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The ignored 10 GiB qualification fixture requires a separate explicit run and is not implied by the workspace test gate.

## System catalog and action inspection

Administrator connections expose reserved `unified` beside writable `default`. Its `public` tables project live schema, index, routine, trigger, JSON-schema/type, tenant, principal, role, membership, policy and authentication metadata. SQL SELECT and native reads share a sealed core snapshot. Authoritative grants remain in their original cores; certificate mappings and root authority remain host-controlled. No user records, certificates, keys or filesystem paths enter this projection. Administrative and ordinary certificate counts remain distinct for each principal.

Autocommit reads refresh metadata; explicit read transactions pin it until rollback. Source databases are sampled independently, without a global atomic snapshot. The administrator-only projection has no persistent store and is bounded by 32 databases, 4096 certificate mappings, 20,000 rows and existing transaction/instance budgets. Rust rejects writes, explicit commits, management, backup and copy even for administrators. Change ordinary database metadata through authorized APIs instead. The reserved name cannot be created, renamed or deleted; an existing physical database with this name fails closed rather than being shadowed.

Memory cache creation fixes storage to `MemoryOnly`. Logic starts with searchable Function, Procedure and Trigger accordions; native or stale-source definitions remain explicitly unclassified and losslessly editable. Trigger edits use atomic drop/register batches, preserving the original on validation failure.

Action inspector shows exact submitted SQL and parameter text or exact typed native/Studio requests, scope, IDs and status. It never fabricates SQL. At most 20 actions and 256 KiB remain in tab memory, with a 64 KiB per-action cap and visible truncation. Identical successful reads coalesce, retaining the latest SQL/write. Profiles, authorization headers and response records are excluded. Clear removes this buffer separately from query-console history.
