# Schema files on PostgreSQL

Status: experimental. `udb` (crate `crates/udb`) pushes a `.udb` schema file onto
PostgreSQL 17 or later, and the generated TypeScript and Go clients run against it. The
schema language is in [schema-language.md](schema-language.md); Redis datasources are in
[redis.md](redis.md).

## Commands

```
udb validate FILE          check a schema file for its datasources, offline
udb format FILE            standard spacing
udb lsp                    language server
udb info --url URL         server version; whether the vector extension is available
udb diff FILE --url URL    print the SQL push would run
udb push FILE --url URL [--accept-data-loss] [--prune] [--no-cluster]
udb cluster check FILE    compare each server's replication with the schema's cluster block
udb migrate dev FILE [--name NAME] [--create-only] [--accept-data-loss]
udb migrate deploy|status FILE
udb migrate resolve FILE --applied NAME | --rolled-back NAME
udb migrate reset FILE --accept-data-loss
udb partitions FILE [--accept-data-loss]    the range partitions the date now needs
udb tenants                the tenants: schemas t_<tenant>
udb advise FILE [--json]   propose partitions and tenant schemas
udb explain FILE [ROUTINE] [--json]    what a routine becomes: its call, its statements, the text pushed
udb stats FILE [--json]    what each datasource's server reports about itself
udb studio FILE [--port PORT] [--open]    the web Studio on every datasource
udb generate FILE          every client and diagram the file's generator blocks name
udb generate FILE --out DIR [--package NAME]    one Go client, by hand
udb diagram FILE --format mermaid|drawio --out DIR [--diagrams LIST]
udb import prisma FILE... [--out FILE]    a Prisma schema as a udb schema (see Moving from Prisma)
udb help [COMMAND]         the full help of a command; also COMMAND --help
udb completions bash|zsh|fish    a shell completion script
```

`FILE` may be left out of every command that takes one. The command then uses `schema.udb`
or `udb/schema.udb` of the directory it runs in and prints `schema: <path>` on standard
error. With neither file, or with both, it stops with a usage error (exit 2) rather than
choose. Migration files are kept beside the schema file, so `udb/schema.udb` has them in
`udb/migrations/`.

A wrong command line exits 2 and names the nearest command; a command that ran and
failed exits 1.

Without `--url`, the URL comes from the variable a `datasource` block names with `url
env("NAME")`, else from `DATABASE_URL`. A datasource's `version` list refuses a server of
another major version before anything is read. A push runs in one transaction and records the
SQL and the schema text in `public._udb_migrations`. Each statement is sent alone, so text
from a schema file cannot add a second command. Servers older than 17 are refused. TLS is
used when the server offers it, verified against the system's root certificates.

A schema with several datasources (see [schema-language.md](schema-language.md), Several
datasources): `validate`, `diff`, `push`, `partitions` and `advise` cover each `postgresql`
datasource in turn, with the models placed in it and nothing else, each over its own
connection, in its own transaction, with its own `public._udb_migrations`. `--datasource
NAME` picks one, and `--url` needs it; each datasource names its own `url env("NAME")`. A
`redis` datasource ([redis.md](redis.md)) has no tables: `validate` checks its models, `push` and `diff` record them, `stats`
and `studio` read it, and the other commands skip it.

`udb generate FILE` runs each `generator` block in the file (see Generators below):
`typescript` and `go` clients, `mermaid` and `drawio` diagrams. The Go client is PostgreSQL
only.

## Adopting a database

`udb adopt [FILE]` takes over a database another tool made (Prisma's migrations, SQL by hand)
without rewriting it. A push compares what it made through `udb:` comments; objects made
elsewhere carry none, so a push would drop and make them again. Adopt settles that:

- An index, a SQL or sequence default, a generated column or a trigger that the schema
  declares under the name the database uses is made again on an empty copy of its table, or
  in a savepoint that is rolled back, and compared with the live one as the server prints
  both. When they are the same, only its comment is written.
- What is left must be marking only: comments, `CREATE OR REPLACE` of the schema's
  functions, set defaults, sequences that already exist. Anything that would create, drop or
  change a table, column, key, index or check is printed, and nothing is changed.
- It runs in one transaction, recorded in the history like a push. Afterwards `udb diff`
  plans nothing.
- Not compared: check constraints made elsewhere (their names differ from the schema's) and
  foreign keys whose `ON UPDATE` is not the default (the schema has no `onUpdate`; the key
  keeps it). Source: `crates/udb/src/adopt.rs`;
  `adopt_marks_a_database_another_tool_made_and_then_nothing_is_left_to_plan` in
  `crates/udb/tests/pg.rs`.

`udb pull [--out FILE]` writes a schema file from the database at `--url` or
`DATABASE_URL` (`--out` names a new file; without it the schema is printed). Tables become
models (a table name that is not a model name is mapped), columns fields with their exact
type and `@db` storage, foreign keys relations with their back-references (named by the
key when two models share more than one), defaults (`now()`, `uuid()`, literals, enum values,
`sequence:`, else `sql:`), generated columns `@@generated`, indexes `@@index` with their
method, operator classes, condition or expressions, checks `@@check`, and the functions in
`public` and the models' triggers `sql` blocks. What has no exact form is left out and listed
as `skipped: …`, and the exit status is 2: a table without a primary key, a column type the
language lacks (`json`, unbounded `numeric`, `money`, extension types), partitioned, sharded
and tenant tables, descending or collated index columns, overloaded functions. A foreign key
`ON DELETE NO ACTION` is written as `Restrict` and listed. Then `udb adopt` takes the database
over (above). Source: `crates/udb/src/pull.rs`;
`pull_writes_a_schema_that_adopts_the_database_it_was_read_from` in `crates/udb/tests/pg.rs`.

## Migration files

`push` makes one database match the file. `migrate` writes each change down first, so the
same reviewed SQL reaches every database in the same order.

```
schema.udb
migrations/<datasource>/                 "default" when the schema declares no datasource
  migration_lock.toml                    provider = "postgresql"
  20261209143000_add_orders/migration.sql
```

- A `migration.sql` holds statements separated by a line `--> statement-breakpoint`. Each
  piece is sent alone, as a push sends its statements, so a piece with two commands is
  refused by the server. The file is yours to edit before it is applied.
- An applied migration is a row in `public._udb_migration_history`: its name and the SHA-256
  of its file. A schema file cannot declare that table, and a plan never touches it. A
  migration and its row are one transaction: one that fails leaves neither.
- **`migrate dev`** applies the pending files, then creates a shadow database
  (`udb_shadow_<n>`) on the same server, replays every file into it, and plans from that
  database to the schema file. That plan is the new migration: it follows from the files, not
  from whatever the development database holds. The shadow is dropped, also on failure. The
  login needs `CREATEDB`. A migration that can lose data is refused without
  `--accept-data-loss`, and then carries `-- data loss:` comments. `--create-only` writes
  the file and stops. Afterwards the development database is compared with the schema file;
  a difference means it was changed outside the files, and is reported.
- **`migrate deploy`** applies the pending files in name order. It never plans and never
  writes a file: it is the command for production.
- **`migrate status`** lists each migration as applied, pending, modified since it was
  applied, applied with its file missing, or not applied and older than an applied one. It
  exits 1 unless all are applied and unchanged. `dev` and `deploy` refuse to run past the
  last three states.
- **`migrate resolve --applied NAME`** records a migration without running it: on a
  database that was pushed before it had files, `migrate dev --create-only` then
  `resolve --applied` adopts it. **`--rolled-back NAME`** removes the row, so it runs again.
- **`migrate reset --accept-data-loss`** drops every schema in the database and applies
  every file, in one transaction.
- A role is created inside `DO … EXCEPTION WHEN duplicate_object`, since roles belong to the
  server and a second database there replays the same file. A managed role that no file
  creates (an earlier push made it) is written into the next migration.

Limits. `@@tenant`, range-partitioned and `@@shard` models are refused by `migrate dev`: one
file cannot name every tenant's schema, range partitions depend on the date and are changed
by `udb partitions` outside the files, and a shadow database has no Citus workers. Use
`push` for those. There are no down migrations. Two migrations cannot be written within one
second. Nothing stops a `push` to a database that has migration files; `migrate dev` then
reports the difference. A shadow database on another server (`--shadow-url`) is not built.

## Moving from Prisma

```
udb import prisma schema.prisma [domain.prisma …] [--out schema.udb]
```

`udb import prisma` converts the files of a Prisma schema (a multi-file schema is every
file named) into one udb schema, so a Prisma and PostgreSQL project can keep its database
and move to udb. It reads the files alone and connects to nothing. Without `--out` the
schema goes to standard output. Notes go to standard error, each at its place in a Prisma
file, for what converts but behaves differently. A construct udb cannot hold as Prisma's
migrations made it is refused, every one as `file:line:col: message`; then nothing is
written and the command exits 1. The text produced is parsed and formatted by udb before it
is written; a schema it refuses would be a bug in the importer.

| Prisma | udb |
| --- | --- |
| `datasource` with provider `"postgresql"` | no datasource block: the schema targets one PostgreSQL |
| `generator`, `previewFeatures` | dropped |
| `enum` | `enum` |
| `model`, `@@map("t")`, `@@schema("s")` | `model`, `@@map("t")`, `@@namespace("s")` |
| `String`, `@db.Text` / `@db.VarChar(n)` / `@db.Uuid` | `Text` / `Varchar(n)` / `Uuid` |
| `Boolean` | `Bool` |
| `Int`, `@db.Integer` / `@db.SmallInt` | `Int @db(Int32)` / `Int @db(Int16)` |
| `BigInt` | `Int` |
| `Float`, `@db.DoublePrecision` / `@db.Real` | `Float` / `Float @db(Float32)` |
| `Decimal @db.Decimal(p, s)`, `p` ≤ 38 | `Decimal(p, s)` |
| `DateTime` | `Timestamp(3) @db(NoTimeZone)`, Prisma's `timestamp(3)` |
| `@db.Timestamptz(p)` / `@db.Timestamp(p)` | `Timestamp(p)` / `Timestamp(p) @db(NoTimeZone)`; `p` = 6 is plain `Timestamp` |
| `@db.Date`, `@db.Time(p)` | `Date`, `Time(p)` (6: `Time`) |
| `Json`, `Bytes` | `Json` (jsonb), `Bytes` |
| `T[]`, `T?` | `T[]`, `T?` |
| `Unsupported("t")? @default(dbgenerated("SQL"))` | `@@generated(column: …, type: "t", sql: "SQL")`; an `@@index` naming it indexes `expressions: ["column"]` |
| `@id`, `@@id([a, b])` | `@id`, `@@id([a, b])` (the key's name is `<table>_pkey` in both) |
| `@unique`, `@@unique([a, b])` | the same; with a `map:` other than `<table>_<columns>_key`, or a `where:`, `@@index([…], name: "map", unique: true)` |
| `@map`, `@updatedAt` | `@map`, `@updatedAt` |
| `@default(autoincrement())`, `now()`, a literal | the same; a `Json` literal is `sql: "'…'::jsonb"`, a `Decimal` one `sql: "…"` |
| `@default(uuid())` | `uuid()` on a `Uuid` field, `sql: "gen_random_uuid()::text"` on a text one |
| `@default(cuid())`, `nanoid()`, `ulid()` | no default, and a note: Prisma's client made the value, so a create gives it |
| `@default(dbgenerated("nextval('s'::regclass)"))` on an `Int` | `@default(sequence: "s")` |
| `@default(dbgenerated("SQL"))` | `@default(sql: "SQL")` |
| `@relation(name?, fields, references, onDelete?)` | `@relation("name"?, fields:, references:, onDelete:)`; without `onDelete`, Prisma's own: `Restrict` when required, `SetNull` when optional |
| `onUpdate` | dropped, with a note when it is not `Cascade`: udb restricts updates of a referenced key |
| back-references (`Post[]`, `Profile?`) | the same |
| `@@index([f], map?, type?, where: raw("SQL"))` | `@@index([f], name: "map", type: Gin \| Hash \| Gist \| Brin, where: "SQL")`; a name equal to `<table>_<columns>_idx` is left out, `BTree` is the default |
| `@@index([f(ops: JsonbPathOps)], type: Gin)` | `ops: [f: "jsonb_path_ops"]`: Prisma's class in PostgreSQL's spelling |
| `///` comments | `///` comments |

Refused, with the reason at the place:

- a datasource provider other than `"postgresql"`, and `relationMode = "prisma"` (the database
  then has no foreign keys); `view` and composite `type` blocks;
- `@map` on an enum value, `@@map` or `@@schema` on an enum: udb names an enum's type and
  values as written, in `public`;
- `@ignore` and `@@ignore`; a model without `@id` or `@@id`;
- native types udb has no storage for (`@db.Char`, `@db.Xml`, `@db.Inet`, `@db.Money`,
  `@db.Timetz`, `@db.Oid`, …), `@db.VarChar` without a length, `@db.Decimal` without
  precision, `Decimal` without `@db.Decimal` (Prisma's `decimal(65,30)`; udb's precision is at
  most 38), `@db.Json` (udb's `Json` is jsonb);
- `Unsupported(…)` without `@default(dbgenerated("SQL"))`, a required one (a generated column
  may be null), and a second one in a model (udb takes one `@@generated` per model);
- list defaults holding other than numbers, strings, booleans and enum values (a plain list default
  is `sql: "'{…}'"`, and a `nextval` default on a field that is not `Int` is `sql:`), `uuid(7)`,
  `dbgenerated()` without its text,
  string defaults on `DateTime` and `Bytes` fields;
- `onDelete: SetDefault` (`NoAction` is kept as `NoAction`); a foreign key `map:` other than
  `<table>_<columns>_fkey`, which is udb's name for it;
- an implicit many-to-many relation (two list fields, no join model): Prisma keeps its rows in
  a table of its own, so declare the join model;
- `sort: Desc` and `length:` on an index field, `type: SpGist`, `clustered`, `@@fulltext`, a
  `where:` that is not `raw("SQL")`;
- a name Prisma derives that is longer than PostgreSQL's 63 bytes: the database holds a
  shortened one, so give it `map:` with that name.

Limits. Prisma Migrate creates a list column without `NOT NULL`, and udb's `T[]` is `NOT
NULL`: against such a column a push sets `NOT NULL`, which fails while a row holds NULL, and
each list field gets a note. `@updatedAt` is set by a trigger on update; Prisma's client also
set it on create, so a required one without a default gets a note. A `timestamptz(6)` column
is `Timestamp` in udb, which a plan compares with PostgreSQL's spelling `timestamp with time
zone` and so reports as a type change; an index with a `type`, `ops` or `where` is compared
by the comment udb keeps on it, which Prisma's has not, so a plan drops and makes it again
under its name. Recording those as they are is adoption's work, which this command does not do.
`crates/udb/tests/prisma.rs` applies the SQL Prisma Migrate writes for
`crates/udb/tests/fixtures/prisma` and checks that the converted schema plans no table or
column to create or drop there, and that pushing it leaves every column type, index and
constraint as Prisma made it.

## Statistics

`udb stats FILE [--datasource NAME] [--json]` prints what each datasource's server reports
about itself. It only reads.

- PostgreSQL: server version, uptime, database size, connections by state against
  `max_connections`, the longest running statement, commits and rollbacks, buffer cache hit
  ratio, rows returned, fetched, inserted, updated and deleted, deadlocks, temp bytes.
- Streaming replicas with their replay lag. The list is empty on a standby and for a role
  that cannot read `pg_stat_replication`.
- Per table: estimated rows, size, inserts, updates and deletes. A partitioned table counts
  its pieces.
- The ten statements with the most total time, when the `pg_stat_statements` extension is
  installed in that database; otherwise it is reported as absent.
- Redis: `INFO`: version, role, uptime, memory used, peak and limit, clients, commands per
  second and in total, keyspace hits and misses, expired and evicted keys, CPU seconds, keys
  per database.
- Counters are totals since the server's statistics were last reset.
- Text output escapes control characters in anything the server supplied.
- Not reported: the host's CPU, memory and disk. A database connection cannot see them.

Source: `crates/udb/src/stats.rs`.

## Cluster

For a datasource with a `cluster` block ([schema-language.md](schema-language.md), Cluster).

**One reading.** One read-only statement returns one JSON document: role, position,
standbys with state, sync state and lag, slots with the WAL they hold, each declared
parameter with what the server holds, publications, and every difference from the
declaration (`drift`). The declaration enters the statement as a quoted literal and the
server computes the drift, so `udb stats` (its `cluster` field, also in `--json`), `udb
cluster check` and `udb push` cannot disagree. No address is read or returned. A role without
`pg_monitor` is told that it cannot see replication; a standby is never reported as not
connected because the role could not look.

**`udb cluster check FILE`** prints the reading and exits 1 when a declared standby, slot,
parameter or publication is not as the schema says. It only reads. A standby with `url
env("NAME")` whose variable is set is asked too: it must be in recovery and stream through
its declared slot. The variable is named in a message; the address never is.

**`udb push`** with a `cluster` block:

1. Prints, first, the mode of each capability and why:

   ```
   cluster main
     system        verify   role "app_owner" is not superuser and holds no ALTER SYSTEM grant on every parameter
     database      apply
     slot eu, us   apply
     publication   apply
     standby eu, us   verify (always)
   ```

   The mode is read from the catalogs at each push and nothing is tried: `system` and
   `synchronous` apply for a superuser or a role granted `ALTER SYSTEM` on that parameter,
   with `allow_alter_system` on; `database` for the database's owner; slots for a role with
   `REPLICATION` while `max_replication_slots` has room; publications for a role with
   `CREATE` on the database that owns every named table. `manage "verify"` puts all of them
   in verify. A physical standby is always verified: no statement makes one.
2. Refuses, before any change, a difference it may not change: a declared standby that is
   missing, not streaming, over its `lag`, async where the schema makes it synchronous, or
   not using its slot; a parameter the server does not have; anything that differs in
   verify mode; a publication of that name that udb did not make. The message lists every
   difference and ends `nothing was changed`.
3. Runs what cannot be in a transaction, each statement recorded as its own
   `public._udb_migrations` row: `ALTER SYSTEM SET` per changed parameter, one
   `pg_reload_conf()`, `pg_create_physical_replication_slot`. A value already written to
   `postgresql.auto.conf` that waits for a restart is not written again.
4. Runs the schema's transaction, which also holds `ALTER DATABASE … SET` and the
   publication statements, after the tables they name. A publication udb makes carries the
   comment `udb: managed publication`; only those are changed or dropped.
5. Prints `restart needed: NAME` for each parameter that waits for one. udb never restarts a
   server.

Pushing the same block again plans nothing and records nothing. What is live and not in the
schema (a physical slot, a publication udb made) is a `note`; `--prune` drops the
publication, and the slot only when nothing uses it. `--no-cluster` skips all of the above,
says so on its first line and in the ledger row; it is for a database with no standby and
for a schema fix while a standby is down.

**`udb diff`** with a `cluster` block prints what a push would do about it and changes
nothing: `-- cluster NAME` and the mode table as comments, each statement that would run
before the transaction marked as such, then the schema's statements, then the database
settings and publications. What would refuse a push is printed as
`cluster: a push would be refused: …`; `diff` still exits 0. `--no-cluster` leaves the block
out.

**`udb migrate deploy`** with a `cluster` block does for it what a push does. It prints the
modes, refuses on a difference before anything changes, runs what cannot be in a
transaction (each statement its own `_udb_migrations` row), applies the pending files, and
then runs `ALTER DATABASE … SET` and the publication statements in one transaction with one
`_udb_migrations` row. They come after the files because a publication names tables the
files create, and they are not written into a migration file: `migrate dev` plans the
tables only, and a database deployed from files gets its cluster from the schema file, at
deploy. `--no-cluster` applies the files alone. Deploy never prunes.

**The status reading in clients and the Studio.** The reading is one read-only statement
that returns one JSON document, with the declared values in it as literals, so the server
computes the drift. `udb generate` renders it and embeds it in the client of a datasource
that has a `cluster` block:

```ts
const c = await db.cluster.status(); // rt.ClusterStatus
c.role; c.position; c.standbys; c.slots; c.settings; c.publications;
c.drift; // [{ what: "standby dr", problem: "not connected", kind: "standby" }]
```

```go
c, err := db.Cluster(ctx) // *ClusterStatus, the same fields
```

It is the document `udb stats --json` gives as `cluster`, and what `udb cluster check`
compares. It runs on the client's connection as its role: without `pg_monitor` the result
has `visible: false` and reports no standby as missing. A client of a datasource without
the block has no such call, and is byte for byte what it was. A model named `Cluster` beside
a `cluster` block is refused by the generators. The Studio's Monitor shows the same
reading, which it gets from `udb` with the rest of the sample, as a **Cluster** panel in
place of the Replicas tile: standbys with state, sync role, lag and slot; slots with the
write-ahead log each holds back; the declared parameters with what the server holds and
`restart needed`; publications; and every drift line. No address is in the reading.

**Read routing.** Nothing in PostgreSQL sends a query to a standby: a standby answers what
connects to it. A `standby` with a `url`, or a `reader`, lets the generated client read
there. The schema decides what may be routed; the application hands over one connection
per name; the client chooses per call.

```ts
const db = await createClient(nodePostgres(process.env.DATABASE_URL!), {
  standbys: { eu: nodePostgres(process.env.DATABASE_EU_URL!) }, // keys are the schema's standbys
  reader: nodePostgres(process.env.DATABASE_READER_URL!),       // with `reader` in the block
});
db.orm.routed; // where the last routable read went: { target: "standby", standby: "eu" }
```

```go
db := store.New(primary)                                   // a *sql.DB
err := db.Route(ctx, store.Standbys{Eu: eu, Reader: reader}) // each a *sql.DB; nil: not read from
db.Routed()                                                // Route{Target, Standby, Pinned}
```

| Call | Goes to |
| --- | --- |
| a model read outside a transaction: TypeScript `findMany`, `findFirst`, `findUnique`, `count`, `aggregate`, `groupBy`, includes, `traverse`, `search`, `nearest`; Go `FindMany`, `FindFirst`, `Count`, `Aggregate`, `GroupBy` | a standby |
| a `function` proven to only read (no write, no procedure, only functions that themselves only read, no `MemoryOnly` model) | a standby |
| a transaction that only reads: TypeScript `db.read(…)` and `db.as(…, …, { read: true })`; Go `db.Read` and `db.AsRead` | a standby |
| any other function, a `procedure`, an `action`, every write | the primary |
| anything inside `transaction`/`Tx` or `as`/`As`; `queryRaw`, `executeRaw` | the primary |
| a read of a `@@storage(MemoryOnly)` model | the primary: an unlogged table is not on a standby |

- **Connect.** The client asks each connection `pg_is_in_recovery()`: the first must be the
  primary and each standby a standby, or the client is refused before any call. A name the
  schema's block does not let clients read from is refused. A standby left out is not read
  from; with none the client is what it was.
- **Your own writes.** A client never reads from a standby anything older than its own
  last committed write. After a write, the next routable read takes the primary's
  `pg_current_wal_lsn()` and uses a standby only once its `pg_last_wal_replay_lsn()` has
  reached it; until then the read runs on the primary (`pinned: "after-write"`). The rule
  covers one client object.
- **Other writes: the `lag` bound.** A standby is read from while it has replayed the
  position the primary had `lag` ago (`5s` when the block gives none; a `reader` takes the
  smallest `lag` of the block). The primary's position is sampled, and a standby asked, at
  most once a second, so a read may be up to one second staler than the bound. A standby
  behind its bound is skipped (`pinned: "lag"`) until it catches up.
- **Failures.** With no usable standby a read runs on the primary. A read a standby fails
  (it cancelled the query to replay, or is gone) is retried once on the primary, which is
  safe because nothing was written.
- Standbys take turns. In TypeScript all statements of one read run on one standby.
- For a datasource without a routed standby the generated client is byte for byte what it
  was, and no statement it sends differs.

**Transactions that only read.** `db.read((tx) => …)` (Go: `db.Read(ctx, func(tx *DB) error)`)
runs its work in one `REPEATABLE READ`, `READ ONLY` transaction: one snapshot for every
statement in it. An application that runs each request inside `as` reads from a standby
with `db.as(auth, work, { read: true })` (Go: `db.AsRead(ctx, auth, fn)`).

- **Where.** On a standby, chosen as a single read's is: never one behind this client's own
  last write (then the primary, `pinned: "after-write"`) nor behind its `lag`. Without a
  standby, on the primary. The client needs no cluster block for `read`: it is then a
  read-only transaction on its one connection.
- **Writes.** In TypeScript `tx` refuses every write, procedure and action before anything
  is sent (`this transaction only reads`). What the client cannot see into, a raw statement
  or a function that writes, is refused by the server, as is every write in Go: SQLSTATE
  25006, `cannot execute … in a read-only transaction`. Either way it fails, and is made
  nowhere.
- **`as`.** The role and the `auth` values are set in the transaction on the standby. With
  `auth from Model` the row a request runs as is read on the primary first, in a
  transaction of its own: on a standby a role just taken away would go on applying for as
  long as the standby is behind. No such row is refused before a standby is asked anything.
- **Failures.** A standby that fails part-way is not tried again on the primary: the work
  would run twice. The error is the caller's.
- A `MemoryOnly` model inside one: TypeScript refuses it by name while the transaction is
  on a standby; in Go the standby refuses the statement. Go's `Read` and `AsRead` need a
  client over a `*sql.DB` or `*sql.Conn`, not one inside `Tx`.

Not in routing: skipping the
position check when the schema's `synchronous` line already guarantees it; carrying a
position between processes (`db.position()`, `db.after(token)`); the trace hook's `target`
and `pinned` (the client's `routed` says where the last read went); in the Go client,
relation loads, traversals, `Search` and `Nearest`, which stay on the primary. The Go
client takes any statement sent to the primary as a possible write, so a read that stayed
there costs the next routable read one position check. Failover is not handled: after a
promotion the recovery check at connect fails and says so.

Run on 2026-12-13 against a `postgres:17` primary and its streaming standby in Docker
(`UDB_PG_URL`, `UDB_PG_REPLICA_URL`): `test/route.test.ts` and `go test ./routed/` (pgx and
lib/pq). A transaction that only reads runs on the standby (`pg_is_in_recovery()` true,
`transaction_read_only` on) and sees the rows there; with replay paused after a write of
the same client it runs on the primary instead, still read-only; a write in it is refused
by the TypeScript client before it is sent, and a raw one, and every one in Go, by the
server with 25006, and the row is nowhere afterwards; `Read` inside `Tx` is refused. On one
server: `as(…, { read: true })` and `AsRead` give the role's rows and refuse a write for
the transaction it is in (`test/access.test.ts`; `TestGeneratedClientOnPostgres`, on
`pgvector/pgvector:pg17`).

**Logical replication: `subscription` and mirrors.** A `publication` in one datasource and
a `subscription` to it in another make the published models tables of both: where they are
published they are written; in the subscribing datasource they are **mirrors**, filled by
replication.

- **Push order.** A datasource that subscribes is pushed first, whatever the file's order:
  its mirror tables, and a column added to one, are there before the publisher sends rows
  of that shape. Then the others, with their publications. The subscriptions are made
  last, once every datasource's transaction has committed.
- **The mirror table** has the model's columns, primary key and indexes, without column
  defaults, foreign keys, triggers or policies. It is part of the subscribing datasource's
  pushed state: `diff`, `push` and migration files create and change it as any table.
- **Creating the subscription** cannot run in a transaction and starts a copy of the
  tables: `CREATE SUBSCRIPTION name CONNECTION '…' PUBLICATION pub`, one recorded step. The
  connection string is read from the variable `connect env("NAME")` names, sent in that one
  statement, and recorded in `_udb_migrations` as `CONNECTION env(NAME)`. udb never prints
  or stores it. A subscription that cannot be created is reported by its SQLSTATE alone: the
  server's message can repeat the address, so it is withheld.
  PostgreSQL itself keeps it in the subscriber's `pg_subscription`, readable by superusers.
- **A table added later.** When a mirror table is not among the tables the subscription
  receives (a model was added to the publication), the push runs
  `ALTER SUBSCRIPTION name REFRESH PUBLICATION`, recorded.
- **Modes.** A subscription is applied by a superuser, or by a member of
  `pg_create_subscription` with `CREATE` on the database; otherwise, and under
  `manage "verify"`, it is verified: a missing one refuses the push before anything is
  changed, naming the publication to subscribe to. In either mode a subscription that is
  disabled, or on another publication than the schema names, refuses the push.
- **Status.** The reading lists the database's subscriptions with whether each is enabled
  and its worker running. `udb cluster check` exits 1 for a missing, disabled or stopped
  one. A stopped worker does not refuse a push: the push may be what repairs it.
- **Limits, shown rather than hidden.** A subscriber accepts writes: udb's clients refuse
  them on a mirror, SQL from elsewhere does not, and a conflicting row stops the apply
  worker (the status says `its worker is not running`). Removals are not reordered: a
  column dropped from a mirrored model is dropped on the subscriber first, and replication
  into that table stops with an error until the publisher has dropped it too, moments
  later in the same push. A mirror keeps no relation, so the subscribing client has no
  include across mirrors. A subscription is not removed by `--prune`; drop it by hand. A
  logical subscriber is not routed to. `udb.outbox` is never published: a publication lists
  models, and the outbox is not one.

Not built: `ALTER SYSTEM
RESET` of a parameter the schema dropped; `system` inside a `standby`; refusing a push whose
later step depends on a value that still waits for a restart. Two schema files that set
`system` on one server see each other's values as drift.

Source: `crates/udb-schema/src/cluster.rs`, `crates/udb/src/cluster.rs`,
`crates/udb/tests/cluster.rs`.

## Studio

`udb studio FILE [--port PORT] [--open]` starts the web Studio (in `studio/`, needs Bun)
on every datasource of the schema. The port defaults to 5555; 0 picks a free one.

- Browse tables (PostgreSQL) or the hashes under a model's key prefix (Redis).
- Run SQL, or one Redis command.
- Watch the statistics `udb stats` prints, refreshed every two seconds.
- An entity diagram for PostgreSQL.
- Insert, edit and delete one record. Values travel as parameters; PostgreSQL converts
  them to the column types.
- A graph of records along foreign keys, with a preview of the statements read.
- It serves 127.0.0.1 only and has no sign-in. Every API call must be a POST of JSON that
  names the Studio's own host and origin: a page of another site cannot state that origin,
  and a name rebound to this address does not have that host. Nothing stops another
  program or user on the same machine: while the Studio runs they can read and change the
  schema's databases through it, without knowing the connection URLs. Stop it when done,
  and do not run it on a shared machine. The browser opens only with `--open`. Each datasource's URL is read
  from its `url env("NAME")` variable by the `udb` process and is never sent to the browser.

Limits:

- Records are inserted, edited and deleted one at a time, found by their whole primary key (Redis: the key after the model's prefix). A table without a primary key, a key or value longer than 4,096 characters, and several rows at once are changed in the console, which runs as written and is not undone. A record change runs in a transaction that is kept only when it changed exactly one row; console statements are not wrapped.
- The graph follows foreign keys from a start record, or from a table's first 25 rows: at most 3 hops, 25 rows for each relationship of a record, 200 records. It shows the statements it ran. It does not draw `@edge` traversals as such and has no query language of its own.
- A console result shows at most 5,000 rows, and a value at most 4,096 characters.
- Rows selected on a page (up to 100) are deleted together, in one PostgreSQL transaction, or
  exported as CSV or JSON. Redis keys are deleted one by one.
- Consoles (up to 12 a datasource) and the last 50 runs are kept in the browser's storage.
- Redis pages come from `SCAN`, which has no order, and a page looks through at most 20,000
  keys.
- Redis commands that change or block the shared connection (`SELECT`, `AUTH`, `HELLO`,
  `SUBSCRIBE`, `MONITOR`, `CLIENT`, …) are refused.

Source: `crates/udb/src/studio.rs`.

## Mapping

| Schema file | PostgreSQL |
|---|---|
| `Int`, `Float`, `Bool`, `Text`, `Varchar(n)`, `Bytes`, `Uuid` | `bigint`, `double precision`, `boolean`, `text`, `character varying(n)`, `bytea`, `uuid` |
| `Decimal(p, s)` | `numeric(p,s)` |
| `Timestamp`, `Timestamp(p)` | `timestamp with time zone`, with precision |
| `@db(Int32)`, `@db(Int16)`, `@db(Float32)`, `@db(NoTimeZone)` | `integer`, `smallint`, `real`, `timestamp without time zone` (with precision), for the field or its list's items |
| `Date`, `Time`, `Time(p)`, `Interval` | `date`, `time without time zone`, `interval` |
| `Json`, a declared `type`, lists of a declared `type` | `jsonb` |
| a declared `type` | also a `CHECK` that the value has the declared shape |
| `T[]` | `T[]`; nested lists are the same PostgreSQL type |
| `enum` | `CREATE TYPE ... AS ENUM` in `public` |
| `@default(uuid())`, `@default(now())`, literal | column `DEFAULT` |
| `@default(sql: "…")` | column `DEFAULT` with the text as written; PostgreSQL rewrites it, so the text is also the column's comment `udb:default …`, which a push compares |
| `@default(autoincrement())`, `@default(sequence: …)` | `CREATE SEQUENCE IF NOT EXISTS … START WITH … INCREMENT BY …`, `DEFAULT nextval(…)`, and `ALTER SEQUENCE … OWNED BY` the column. Changing `start` or `step` of an existing sequence is not planned |
| `@updatedAt` | a `BEFORE UPDATE` trigger `<table>_touch` and its function, which set the columns to `now()` |
| `@relation`, `@edge` ends | foreign keys with `ON DELETE` |
| `@unique`, `@@unique`, `@@index` | unique and plain indexes; with `type`, `ops`, `where` or `expressions`, `CREATE INDEX … USING method (…) WHERE (…)`, its definition kept as the index's comment |
| `@@check` | `CHECK`, text passed as written |
| `@@jsonIndex` | index on `JSON_VALUE(column, path RETURNING type)` |
| `@@search` | GIN index on a weighted `tsvector` expression; with `stored: "column"`, a `tsvector GENERATED ALWAYS AS (…) STORED` column of that name (its expression also its comment) and a GIN index on it |
| `@@generated` | `name type GENERATED ALWAYS AS (sql) STORED`, the text also the column's comment, which a push compares; a changed expression is `SET EXPRESSION` |
| `Vector(n)` | `vector(n)` of the pgvector extension, which the push creates |
| `@@vectorIndex(field, metric: cosine \| l2 \| ip, name: "…")` | HNSW index with the metric's operator class, `WHERE (…)` with `where` |
| `@@namespace` | schema |
| `@@storage(MemoryOnly)` | `UNLOGGED` table |
| `@@partition(range \| list \| hash: f, …)` | `PARTITION BY RANGE \| LIST \| HASH`, pieces named `<table>_p2026_12` (range), `<table>_<group>` (list), `<table>_h0`… (hash), and `<table>_default` for range and list |
| `@@tenant` | the table in each tenant's schema `t_<tenant>`; clients name it without a schema |
| `@@shard(key: f)`, `@@shard(reference)` | `create_distributed_table`, `create_reference_table` of the `citus` extension |
| `@was`, `@@was` | `RENAME COLUMN`, `RENAME TO` |

## What PostgreSQL does not take, and limits

- Rejected, not approximated: `File` columns, and `@@search` with `k1`, `b`, stop words, typo tolerance, prefix, ranking, distinct,
  snippets or sort settings. Facets are accepted; they need nothing from the index.
- `@@storage(MemoryOnly)` is an `UNLOGGED` table, which is not memory only:
  rows skip the write-ahead log, are emptied after a crash and are not replicated, but they
  are written to data files on disk. Chosen by the owner on 2026-12-08. A logged table cannot
  hold a foreign key to an unlogged one; PostgreSQL refuses such a push.
- Search ranks with `ts_rank`, not BM25. Field weights become classes A to D, so at most four
  distinct weights. The analyzer `x_vN` is the text search configuration `x`; `unicode_v1`
  is `simple`. The query text is PostgreSQL's web search syntax.
- Graph traversal is a recursive query over the edge table, nearest records first: at most
  eight hops when both ends are one model (never returning the start), one hop between two
  models (a record whose key equals the start key is still returned).
- A transaction is `REPEATABLE READ`; a write conflict is the error `Conflict`.
- A sum over an `Int` field is read back as an integer although PostgreSQL computes a numeric.
- Enum values can be added, in place. Removing or reordering them is refused.
- Every column type change needs `--accept-data-loss`, including widening ones.

## Partitions

- Range pieces follow the server's clock in UTC: bounds are written with `+00`. A push makes
  the current period and `ahead` more; it never drops a piece.
- `udb partitions FILE` makes the pieces the window now needs. With `--accept-data-loss` it
  also detaches and drops pieces more than `keep` periods old; without it, it lists them.
  Only pieces with this tool's names are considered. It is idempotent, so it can run from
  cron, and it records what it ran in the migration history like a push.
- A row whose range period has no piece lands in the default piece. Making a piece for a
  period that already has rows in the default piece fails with PostgreSQL's own message;
  keep `ahead` above zero so that does not happen.
- A foreign key may reference a partitioned table. PostgreSQL adds one internal constraint
  per piece; introspection skips them.
- Refused: changing a table between partitioned and not, or changing its partition key or
  kind (a rewrite of every row); changing or removing a list group or the hash count.

Evidence: `partitioned_tables_push_place_rows_and_keep_their_window` in
`crates/udb/tests/pg.rs`, run on PostgreSQL 17 and 19, checks that a push then plans
nothing, that rows land in their piece, that `EXPLAIN` of a range query reads one piece,
that keys stay unique across pieces, that upkeep drops an old piece only with consent and
then plans nothing, and that each refused change is refused. `examples/store` partitions
`StockEvent` by month.

## Tenants

- `udb push FILE` covers the shared tables only. `--tenant acme` covers them and acme's
  `@@tenant` tables, making schema `t_acme` on first use. `--all-tenants` covers the shared
  tables and every existing `t_*` schema in one transaction: each plan is made against the
  database as the earlier ones left it, so a shared change runs once and a tenant change runs
  in every tenant. `diff` and `partitions` take the same options; `udb tenants` lists them.
- A plan never looks at a tenant schema it was not asked about, so `--prune` for one tenant
  leaves the others alone.
- Keys from a tenant table to a shared one point at `public`; keys between tenant tables stay
  inside the tenant's schema.
- Clients set `search_path` to `"t_<tenant>", public` with `set_config` and a bound
  parameter, after checking the name and that the schema exists (PostgreSQL silently skips
  a missing one). Go `InTenant` sets it for one transaction (`is_local`), so a pooled
  connection returns without it; the TypeScript executor owns its connection, so it sets it
  for the session.
- A push refuses while `public` has a table with a tenant table's name, since a connection
  without a tenant would resolve to it.
- Refused: routines over tenant models; a tenant table whose name a shared table has.

Evidence: `tenant_tables_are_copied_per_tenant_and_kept_apart` in `crates/udb/tests/pg.rs`
(two tenants, keys across schemas, isolation under the search path, pruning per tenant, a
change pushed to every tenant in one transaction, refusals) and
`tenant_tables_are_named_without_a_schema` in `crates/udb/src/go.rs`. The commands were also
run by hand on PostgreSQL 19 with a tenant model that is also range partitioned.

## Shards

- A schema with `@@shard` makes the push run `CREATE EXTENSION IF NOT EXISTS citus`, which a
  server without Citus refuses with its own message, so nothing is applied.
- New tables are made as usual, then `create_reference_table` for reference tables and
  `create_distributed_table(table, key)` for distributed ones, before any foreign key, so
  Citus checks each key as it is added. Distributed tables with keys of the same type are
  placed together (Citus's default colocation).
- Each plan that touches a sharded table starts with
  `SET LOCAL citus.multi_shard_modify_mode TO 'sequential'`: Citus otherwise changes shards
  over parallel connections and then refuses further changes in the same transaction. Later
  pushes (new columns, new partition pieces of a distributed partitioned table) and
  `udb partitions` therefore still run as one transaction.
- Introspection reads `pg_dist_partition`; tables Citus added to its metadata by itself
  (citus local tables) count as not sharded.
- Sharding an existing table, changing its key, or turning it back into a plain table moves
  rows between nodes, and a push refuses it; do it with Citus's own functions, then push.
- Access rules work on sharded tables; triggers do not (the checker refuses them).
- Clients: `db.shard(value)` in TypeScript and `db.Shard(value)` in Go return the client
  limited to one key value. Every read, update and delete of a `@@shard(key:)` model gets
  `key = value`, so Citus sends it to one node. A create fills the key in TypeScript; in Go,
  where the key is a required field, it must match. Another value is refused before any
  statement. Reference and unsharded models are unchanged.
- Without `shard`, a TypeScript query on a key-sharded model whose `where` does not hold
  the key to one value or a list (`equals`, `in`, inside `AND`, or in every `OR` branch)
  warns once per model. `createClient(adapter, { strictShards: true })` refuses it instead.
  The Go client does not check unscoped queries, because its conditions are SQL text.

Evidence: `sharded_tables_push_to_citus_and_route_by_key` (reference and distributed tables
in the Citus catalog, a key between shards enforced, a query on the key planned as one task,
a column and partition pieces added in one later push, a key change refused) and
`a_server_without_citus_refuses_a_sharded_push_and_keeps_nothing` in
`crates/udb/tests/pg.rs`, on Citus 13 (PostgreSQL 17, one node holding every shard) and
PostgreSQL 17. Not run: a cluster with worker nodes, rebalancing.

The client scoping is checked by `clients/typescript/test/shard.test.ts` (without a server)
and `shard_limits_key_sharded_tables_to_one_key` in `crates/udb/src/go.rs`, and was run by
hand against Citus 13 with generated Go and TypeScript clients.

## Access

What `role`, `auth`, `@@allow`, `policy` and `@deny` become (see `specs/schema-language.md`,
Access):

- A role is `CREATE ROLE name NOLOGIN`, commented `udb:`, and granted to the pushing login
  `WITH INHERIT FALSE, SET TRUE`: the login may switch to it but does not take on its
  privileges or policies. `inherits` is `GRANT parent TO child`. A role that exists without
  the marker is refused rather than taken over; `COMMENT ON ROLE name IS 'udb:'` hands it
  over. Roles are never dropped, since every database on the server shares them: a role taken
  out of the file loses its privileges here and its memberships in roles the file declares,
  and a note names it.
- A rule is table privileges for its roles (`SELECT`, `INSERT`, `UPDATE`, `DELETE`) and one
  `CREATE POLICY … AS PERMISSIVE FOR <command> TO <roles>` per operation (`FOR ALL` for
  `all`), commented `udb:<hash>`. `where` is `USING`, `check` is `WITH CHECK`. `@deny` turns a
  role's `SELECT` or `UPDATE` into a column list without the denied columns; a deny that a role
  it inherits would undo is refused. Usage on a non-`public` schema, a tenant's included, is
  granted to the roles that need it.
- Row-level security is enabled on a table with rules and not forced, so the owner (the login
  that pushes) is not restricted. It is turned off when the last rule goes, unless the table
  has a policy push did not make. A model taken out of the file but kept (no `--prune`) loses
  its managed policies and privileges and keeps row security on.
- Conditions compile like routines: columns qualified by the table name, queries aliased, text
  through literals. `auth.name` is `(SELECT NULLIF(current_setting('udb.<name in lower case>',
  true), '')::<type>)`: a scalar subquery, evaluated once per statement rather than once per
  row a policy filters. A rule comparing a column with it is one comparison per row, with no
  join, and may use an index on that column. A query inside a condition is itself subject to the role's rules.
- Whenever the rest of a push changes anything, managed policies are dropped first and made
  again last, in the same transaction, so a policy never stands in the way of altering a column
  or replacing a function it uses. Otherwise only a changed policy is replaced.
- Clients: TypeScript `db.as({ role, …auth }, work)` and Go `db.As(ctx, Auth{…}, fn)` begin a
  transaction, `SET LOCAL ROLE`, then one `SELECT set_config('udb.<name>', value, true), …`
  with bound parameters for every value, run the work and commit, so nothing outlives the
  transaction. With `auth from Model`, they first read that row by primary key, as the login
  and before the role switch, and take the role and values from it: one indexed read per
  transaction. They refuse an undeclared role or value, a missing row, or a row whose role is
  not declared, and refuse to run inside another transaction. Clients read back the rows they write, so a role that creates or updates needs
  `read` on those rows.
- With the datasource's `rules "client"`, push makes no roles, privileges or policies and
  removes the ones it made; `udb generate` compiles each model's rules per role (a role's own
  and inherited rules, OR-ed; the hidden columns) with the same compiler, and the TypeScript
  and Go clients apply them inside `as`. A read names `(SELECT readable columns FROM table WHERE
  rule) AS alias` in place of the table, relation filters included; an update or delete adds
  the rule and `(key) IN (readable rows matching the filter)`; an insert or update returns
  whether each row passes the rule, and a failing row aborts the transaction. With `"both"`,
  `as` switches role and checks too. Client checks bind nothing beyond that client.
- Push needs a login that may create roles. Not built: restrictive policies, forced row
  security, logins per end user.

Evidence: `crates/udb/tests/access.rs` on PostgreSQL 17 and 19 (rules enforced per role,
`@deny`, inheritance, one changed policy replaced alone, rules removed, a foreign role refused,
removed roles and models, foreign row security kept, tenant tables);
`clients/typescript/test/access.test.ts` (node-postgres, postgres.js), including the role and values read from an identity row and client-checked rules with no database role; `clients/go/rules_test.go` (client-checked rules on pgx); `examples/store/run.sh` passed on Node, Bun and Go with the datasource set to `rules "client"` (0 policies in the database) and to `"both"`, 2026-12-09;
`TestGeneratedClientOnPostgres` in `clients/go` (pgx, lib/pq); `examples/store/run.sh` (Node,
Bun, Go print the same access lines).

## Advice

`udb advise FILE` proposes how to split data; `--json` prints the same as a list for an agent.
It only reads. With a URL (`--url` or `DATABASE_URL`) it also reads the planner's row
estimates, table sizes and insert, update and delete counts (`pg_class`,
`pg_stat_user_tables`; a partitioned table sums its pieces, a tenant model sums every
tenant's copy). Each piece of advice names the schema text to add, the changes it forces,
what it costs, a confidence and the statistics behind it. The rules:

- Range partitioning for a model with a required time field (defaulted to `now()`, or named
  like `createdAt`) whose table is large (10 million rows or 10 GiB) and mostly added to
  (updates and deletes at most a tenth of inserts). Medium rather than high when other
  models hold keys into it, since those keys would need the time field. Without statistics,
  only a log-like name (`…Event`, `…Log`, `…Audit` and so on) gets a low-confidence guess.
- Hash partitioning on the first key field for a table of 100 million rows or more with no
  time field, at low confidence.
- `@@tenant` for two or more shared models that each hold a key into an `Organization`, `Org`,
  `Tenant`, `Account`, `Workspace`, `Company` or `Team` model, with the schema count and the
  keys that would block it as costs.
- For range-partitioned tables, when a database is given: rows in the default piece, pieces
  the window needs that are missing, and no `keep` on a large table.

Not used yet: `pg_stat_statements` (which columns queries filter on) and shard keys.
Evidence: `advice_follows_size_write_pattern_and_keys` in `crates/udb/src/advise.rs` and
`advise_reads_statistics_and_reports_partition_upkeep` in `crates/udb/tests/pg.rs`, run on
PostgreSQL 17 and 19.

## Explain

`udb explain FILE` prints one line for each function, procedure, trigger and action of the
schema: its datasource, how many of its statements reach the data, how many of those are
loops, and what a client sends to run it. `udb explain FILE ROUTINE` prints that routine in
full; `udb explain ROUTINE` looks in the directory's schema file; `--json` prints the same
as `{"routines": […]}`. It reads the file alone: nothing is connected to, nothing is
measured, and a name the schema lacks exits 1.

```
$ udb explain shop.udb signIn
action signIn(customerId: Int, token: Text, ref: Uuid)    datasource main (postgresql)
  call  BEGIN; SELECT public."signIn"($1, $2, $3); COMMIT
  cost  1 transaction; then the drain: 1 read of the outbox, and 1 FCALL and 1 DELETE per queued write. …
  let c = one(Customer where …)
      reads "action_customers" by its condition: PostgreSQL plans it when it runs
      the first row found, or none
  if (…)
    raise "no such customer"
        fails the call and rolls its transaction back
  set Session { … }
      queues one row of _udb_outbox in this transaction; version: the clock
      after the commit a drain makes it: FCALL udb_cache_apply, one round trip, and one DELETE of the outbox row
  emitted
    | CREATE OR REPLACE FUNCTION "public"."signIn"(…) RETURNS jsonb LANGUAGE plpgsql … AS $udb$
    | …
```

- **call** and **cost**: `SELECT` for a function, `CALL` for a procedure, the
  `CREATE TRIGGER` for a trigger (no round trip of its own), one transaction and then the
  drain for an action that writes redis.
- **The statements** are the ones that read or write rows, call a routine or raise, nested
  as the body nests them; a `let` or an `if` that reaches no data is left out. A `for` over
  rows says `row by row: the body's statements run once per row`; a `batch` says
  `set-based`. A `set` or `delete` of a redis model in an action says what it queues and
  what its version is made of (`outbox`). Statements are named by their form, without a
  file and line: the routine's parsed body keeps no positions.
- **emitted** is the `CREATE OR REPLACE` text push runs, or the Lua of the routine in the
  redis library. For what a redis routine shows per query, see [redis.md](redis.md), Explain.
- A PostgreSQL read says only that the server plans it. Not built: `--plan` (the server's
  generic plan of each statement), `--analyze`, `--deny rows` for a pipeline, the same text
  as hover in the editor, and a comment in the emitted SQL naming its schema line.

Source: `crates/udb/src/explain.rs`, with its tests; `explain_shows_what_a_routine_becomes_without_a_database`
in `crates/udb/tests/cli.rs`.

## Not built

- The client generators behind the `Dialect` interface
  ([schema-language.md](schema-language.md), Several datasources), and one directory per
  engine: the PostgreSQL and Redis modules are where they were.
- Turning an existing table into a partitioned or sharded one (a copy and swap), shard keys
  in `udb advise`, and a check for unscoped queries in the Go client.
- Shard scoping of `search`, `nearest` and traversals in the TypeScript client, and of
  `Nearest` in the Go client.
- Property graphs. PostgreSQL 19.0 answers `CREATE PROPERTY GRAPH` and `GRAPH_TABLE` with a
  syntax error (checked again 2026-12-08), so traversal stays a recursive query on every
  version. Edge models and traversal fields map onto vertex and edge tables if a later
  release accepts them.
- Vector fields in the editor grammars, and `@@vectorIndex` completion.
- MySQL. CockroachDB is untested.
- In the Go client: nested writes in an update (connect, disconnect or delete of related
  records; use `Tx`), nested writes on a client limited by `Shard`, conditions on list or
  free `Json` members of a declared type and JSON paths outside a declared type (use `Raw`),
  aggregates over columns other than numbers and times, `Having` in `Aggregate` (only
  `GroupBy` takes it), and ordering or limiting the records a loader returns per parent.
- Owned runtime files do not receive fixes by themselves: `udb generate --upgrade-runtime`
  brings unedited ones up to date, and an edited one only with `--yes`.
- Formatting inside routine bodies.
- pgcrypto installed in a schema other than `public`: routines call
  `public.gen_random_bytes`, so they fail when it is elsewhere.

## Plugins, function defaults and other keys

- A routine that calls `randomBytes` needs pgcrypto: the push runs
  `CREATE EXTENSION IF NOT EXISTS "pgcrypto" WITH SCHEMA "public"` and routines call
  `public.gen_random_bytes`. The built-in `udb:crypto` plugin is such a routine set.
- `@default(name())` is a column `DEFAULT "public"."name"()`. Those functions are created
  before the table work of a push, since a default must name an existing function. PostgreSQL
  resolves a row variable's table when it makes a function, so a default function that
  declares rows of a table the same push creates is refused with a message; push the table
  first. Defaults are compared without the `public.` and quotes PostgreSQL leaves out when it
  reports them, so a pushed default plans nothing afterwards.
- A type's `[key] Type` line becomes part of its `CHECK`: every key the type does not
  declare must hold a value of that type.
- `for (i in a..b)` is PostgreSQL's integer `FOR` up to `b - 1`.

## Vectors

PostgreSQL has no built-in vector type, in 17 or in 19.0; `Vector(n)` needs the pgvector
extension on the server. A push runs `CREATE EXTENSION IF NOT EXISTS "vector"` first; on a
server without it PostgreSQL refuses (`extension "vector" is not available`) and nothing is
applied. `udb info` says whether it is available. `n` is 1 to 16000; pgvector's HNSW index
takes at most 2000 dimensions and refuses more itself.

The TypeScript client reads and writes a vector as `number[]` and adds
`db.model.nearest(field, vector, { limit, metric?, where? })`, which returns records nearest
first with their distance (`cosine` by default, `l2`, or `ip` as negative inner product).
Records without a vector are never returned.

## Go client

`udb generate FILE --out DIR --package NAME` writes `unified_db.go` (models, rewritten each
run) and, once, `unified_db_runtime.go` (the runtime, the same for every schema, then the
project's own). They form one package over `database/sql` that imports only the standard
library; there is no runtime module to install. The program that uses it picks the driver:
`github.com/jackc/pgx/v5/stdlib` (`sql.Open("pgx", url)`) or `github.com/lib/pq`
(`sql.Open("postgres", url)`). Both drivers hand values over in PostgreSQL's text form, which
the runtime reads itself. Only files carrying the `// @generated` marker are replaced. `gofmt`
formats them when it is installed.

- `New(q)` takes a `*sql.DB`, a `*sql.Conn` or a `*sql.Tx`. `db.Tx(ctx, func(tx *DB) error)`
  commits when the function returns nil, at `REPEATABLE READ` like the TypeScript client;
  inside a transaction already, it runs in a savepoint. `SQLState(err)` gives a database
  error's SQLSTATE on either driver. `db.Read(ctx, func(tx *DB) error)` runs a transaction
  that only reads, and `db.AsRead` one as a role (see Cluster, read routing).
- Each model has a struct, a `…Create` input and a `Table` with `Create`, `FindMany`,
  `FindFirst`, `Count`, `Aggregate`, `GroupBy`, `Update`, `Delete`, `Search` and `Nearest`. In the create input a
  defaulted or nullable column is nil-able; nil leaves the column to the database. A nullable
  column with a default therefore cannot be created as NULL.
- Conditions are typed per column (`PostCols.Views.Gte(5).And(…)`); values always travel as
  arguments. `Update` and `Delete` refuse the empty condition; `All()` means every row.
- Each column's type in `…Cols` carries what PostgreSQL serves for it. `Int` and `Float`
  columns are `NumCol`, `Decimal` `DecimalCol`, `Timestamp` and `Date` `TimeCol`: they make
  aggregates (`Sum`, `Avg`, `Min`, `Max`; a time column `Min` and `Max`), each an `Agg[T]`.
  `db.Post.Aggregate(ctx, where, aggs...)` reads them in one statement as `Totals` (`Count`
  always, each aggregate by `agg.Of(totals)`, nil for NULL: over no rows, or only NULLs).
  `db.Post.GroupBy(ctx, GroupQuery{By, Aggregates, Where, Having, OrderBy, Limit, Offset})`
  returns one `Grouped[Post]` per group: `Key` is a `Post` with the `By` columns filled,
  `Count` and the aggregates as in `Totals`. `Having` is a condition over aggregates
  (`sum.Gt(4)`, `CountRows().Gte(2)`), `OrderBy` may name an aggregate (`sum.Desc()`), and
  groups come in `By` order otherwise. A sum of an `Int` column is read back as an `int64`
  (`sum(…)::bigint`): one beyond it is an error (SQLSTATE 22003), never rounded. `Avg` of a
  number is a `float64`; a `Decimal`'s aggregates stay `Decimal`. `GroupBy` refuses an empty
  `By` and a column of another model.
- A `T[]` column stored as a PostgreSQL array is a `ListCol[E]`: `Has(v)` (`col @> $1`),
  `HasSome(vs)` (`&&`), `HasEvery(vs)` (`@>`) and `IsEmpty()` (`col = '{}'`), the operators a
  GIN index on the column serves. `HasSome` of none matches nothing, `HasEvery` of none every
  list; a NULL list matches none of them. A list of lists stays a plain `Col`; a list of a
  declared type is one JSON value.
- A `Json` column, or one of a declared type or a list of one, is a `JSONCol` with
  `Contains(json.RawMessage)`: jsonb containment, `col @> $1::jsonb`. A declared type's column
  also has `Member`, its members as typed operands: `PostCols.Meta.Member.Minutes().Gte(2)` is
  `("meta"->>'minutes')::bigint >= $1`. `Int` members read as `bigint`, `Float` as `float8`,
  `Bool` as `boolean`, `Text` and enums as text; a nested type is a further `Member` method
  (`Member.Home().Lat()`). A member that is absent or JSON null is NULL. Lists and free `Json`
  members have no member condition, as in the TypeScript client. Members compare and order;
  they cannot be set or grouped by.
- Each traversal field (`following Customer[] @edge(Follows.followee)` on Customer) adds
  `ReachCustomerFollowing(ctx, key, hops)`. An edge between two models allows `hops` 0 or 1.
- Each relation field is a field on the model struct (`*Target` or `[]Target`) that queries
  leave empty. `db.Load<Model><Relation>(ctx, records)` fills it on every record with one
  query per 500 distinct keys, in the target's primary key order; a record with no related
  rows gets nil or an empty list. Records sharing a target each get their own copy.
- `Where<Model><Relation>(cond)` is a condition on the model: a related record satisfying
  `cond` exists (any related record, for the zero `Cond`). It nests through further relations.
  `Not(...)` of it means no related record matches; a record whose own key is NULL matches
  neither form.
- A create input also has a field per relation. A to-one relation whose key the model holds
  is a `*ToOne[TargetCreate]`: `Connect` a condition exactly one existing record must match,
  or `Create` one to make first (with its own nested writes); its key fills the new record's
  key fields. A list back-reference is a `[]TargetCreate`, a to-one back-reference a
  `*TargetCreate`: created after the record, their key fields filled from it. All of it runs
  in one transaction, or a savepoint inside `Tx`: everything is written or nothing. Inside
  `As` with client-checked rules each record passes the role's rules. The record returned has
  its relation fields empty (`Load…` fills them). A client limited by `Shard` refuses nested
  writes. Key fields given beside a relation input are overwritten, as the TypeScript client
  does.
- Types: `Int` `int64`, `Uuid` `string`, `Timestamp` and `Date` `time.Time`, `Decimal`
  `Decimal` (PostgreSQL's text, such as `"12.50"`, never a float), `Time` `TimeOfDay`
  (`"15:04:05.999999"`), `Interval` `Interval` (PostgreSQL's text), `Json`
  `json.RawMessage`, a declared `type` a struct stored as JSON, `T[]` a Go slice (sent and read
  as array text), `Vector(n)` `Vector` (`[]float32`). `File` fields are refused.

`clients/go` holds the client generated from `clients/go/blog.udb` and its tests, and
`clients/go/relations` a second fixture for relations. The runnable example is
`examples/store`.

## Routines on PostgreSQL

`udb push` compiles each routine ([schema-language.md](schema-language.md), Routines) to
PL/pgSQL in `public`:

| Routine | PostgreSQL |
| --- | --- |
| `function f(…): T` | `CREATE OR REPLACE FUNCTION "public"."f"(…) RETURNS t LANGUAGE plpgsql` |
| `procedure p(…)` | `CREATE OR REPLACE PROCEDURE "public"."p"(…)` |
| `trigger t … on M` | a function `"public"."t"()` returning `trigger`, and `CREATE TRIGGER "t" … ON table FOR EACH ROW [WHEN (…)]` |
| `action a(…)[: R]` | `CREATE OR REPLACE FUNCTION "public"."a"(…) RETURNS jsonb LANGUAGE plpgsql` |

- Every name comes from the schema through quoting and every text value through a literal;
  no schema-file text is pasted into SQL. Parameters and variables are `"_v_name"` and every
  column is qualified by an alias, so a variable is never read as a column.
- Every routine has `SET search_path = pg_catalog, pg_temp` and names everything else with
  its schema, so a closer-typed overload on the caller's path (such as `upper(varchar)` in a
  schema they control) cannot take the place of a built-in inside it. Enum types are created
  in `public` by name for the same reason.
- A `before` trigger returns `NEW` (or `OLD` on delete); an `after` trigger returns `NULL`.
  `raise` is `RAISE EXCEPTION USING MESSAGE`, so the caller receives the text as written.
- `one(…)` and `for` read rows in primary key order.
- Names keep their case: call `orderTotal` from SQL as `"orderTotal"`. The generated clients
  quote it.

Actions. An action's function returns `{"result": …}`:

- `result` is absent without a result type; otherwise a value as text, a row as an array of
  its columns as text in field order (null when the row variable found none), or an array of
  such rows in primary key order. A client reads each text as the column's type: the
  TypeScript client with the reader it uses for `include`, the Go client by sending the
  array back in a second statement of the same transaction that casts each element.
- A redis write is a row of `public._udb_outbox` (`id uuid`, `v bigint`, `op jsonb`,
  `attempts`, `error`, `at`), inserted where the action reaches it. `op` is
  `{"source", "model", "k": key, "f": [fields], "set": […]}` with one string per column in
  field order, each the text to store, or `{"source", "model", "k": key, "del": [key]}` for a
  delete; `k` names the redis row, so a drain can tell the writes of one row. `v`
  is its version: `clock_timestamp()` in microseconds times 1000, plus its place in the
  action. For a redis datasource with `outbox "counter"` it is the timeline, read as
  `('x' || substr(pg_walfile_name(pg_current_wal_lsn()), 1, 8))::bit(32)`, times 10^15,
  plus the next number of the one row of `public._udb_outbox_counter` (`id`, `n`), taken by
  an `INSERT … ON CONFLICT DO UPDATE` whose row lock is held until the action commits; that
  table is pushed, and reserved, with the outbox. The table is part of the pushed state of a datasource whose actions write redis:
  `push`, `diff` and migration files create it as they do a model's table, and drop it,
  as a data loss, once no action writes redis. A model cannot take its name.
- The function also pins `TimeZone`, `DateStyle`, `IntervalStyle`, `bytea_output` and
  `extra_float_digits`, so the text is the same whatever the caller's session has set.
- It is a function like any other for migration: replaced in place, dropped first on a
  signature change, dropped with `--prune` when removed.

Migration. A function or trigger is managed only when its comment starts with `udb:`;
every other function and trigger (an extension's, one made by hand) is never touched. The
comment records a hash of the signature (kind, parameter types, result) and of the
definition.

- A body change: `CREATE OR REPLACE`, in place; its triggers stay.
- A signature change: the old function is dropped first (`CREATE OR REPLACE` would add an
  overload), then created.
- A trigger removed from the file: the trigger and its function are dropped.
- A function or procedure removed from the file: dropped with `--prune`, otherwise a note.
- None of this is reported as data loss: `--accept-data-loss` covers schema changes only and
  cannot see what a routine does when it runs.

PL/pgSQL does not record what a function calls, so dropping a function another one calls
succeeds and the caller fails when it runs. The checker refuses calls to undeclared
routines, which covers routines declared in the same file.

## Generators and typed calls

`udb generate FILE` runs each `generator` block: `go` writes `unified_db.go`; `typescript`
writes `unified_db.ts`; `mermaid` and `drawio` write diagrams. These are regenerated on every run.
Files without the `// @generated` marker are never replaced, and all are checked before any
is written.

### Clients the project owns

No client package is installed. Beside the generated file, `udb generate` writes the runtime
it runs on, and the database adapters, once; after that they belong to the project, to read,
change or delete, like copied components:

| Generator | Written once |
| --- | --- |
| `typescript` | `runtime/values.ts`, `runtime/orm.ts`, `runtime/postgres.ts`, and `adapters/<name>.ts` for each name in the block's `adapters` setting (default `node-postgres, bun, postgres-js`); for a redis datasource, `runtime/kv.ts` and `adapters/node-redis.ts` |
| `go` | `unified_db_runtime.go` |

Each owned file starts with a `// udb:owned <hash>` line recording its body as written. Later
runs leave owned files alone. `udb generate FILE --upgrade-runtime` replaces those whose body
still matches the hash, and lists the edited ones; adding `--yes` replaces those too and keeps
each edited copy beside it as `FILE.bak`.

A TypeScript adapter is one function returning `{ query(sql, params), close() }`: parameters
arrive as PostgreSQL text, and the adapter returns every value as text with its column's
type OID, so the runtime decodes 64-bit integers, decimals and microseconds the same way on
every driver. A statement that fails throws an error whose `code` is the SQLSTATE.

```ts
import { createClient } from "./db/unified_db.ts";
import { nodePostgres } from "./db/adapters/node-postgres.ts"; // or bunSql, postgresJs
const db = await createClient(nodePostgres(process.env.DATABASE_URL!), { tenant: "acme" });
```

- `node-postgres` needs `pg` installed; `postgres-js` needs `postgres`; `bun` needs nothing.
- Bun.SQL sends results in binary and does not say which types they are, so the Bun adapter
  runs statements over the simple query protocol (text results) with each parameter written
  into the statement as an escape string, `E'…'` with every backslash and quote doubled (so it
  reads the same whatever `standard_conforming_strings` is), describes each distinct statement
  once with `PREPARE` for its result types, and wraps a statement that returns rows so each
  row also carries its column names. That costs a round trip the first time a statement is
  seen.
- An adapter keeps one connection for its whole life. The runtime sets the session up once
  (time zone, text styles, a tenant's search path), and a pool that quietly reconnected would
  lose that setup, a tenant's search path included. So the postgres.js and Bun adapters turn
  off connection recycling, and once their connection closes they refuse every later query,
  as a node-postgres client does: connect again with `createClient`.
- An adapter for another driver is a new file in `adapters/` following the same shape.

Functions and procedures become typed calls. Arguments are encoded as the schema types them
and sent as parameters.

- Go: `db.OrderTotal(ctx, orderID) (*int64, error)`, nil when the function returns null;
  `db.Restock(ctx, productID, amount) error`.
- TypeScript: an export per routine, the client first and the arguments by name:
  `orderTotal(db, { orderId }): Promise<bigint | null>`,
  `restock(db, { productId, amount }): Promise<void>`. The older `db.fn.name(…)` still works
  and is marked deprecated.
- A name the target language cannot use (a Go or JavaScript keyword, `ctx`, a method the Go
  client already has) is refused with a message. Triggers get no call.
- Actions are `name(db, { … })` in TypeScript (older: `db.action.name(…)`) and `db.Name(ctx, [redis,] …)` in Go
  ([schema-language.md](schema-language.md), Actions).

`examples/store` runs the same program in both languages against one schema.

## Reads with include

What each client sends for a nested include such as customer → orders → items, with `P`
parents at the top:

| Client | Statements | Round trips | Columns | Slices inside an include |
| --- | --- | --- | --- | --- |
| TypeScript, joined | 1 | 1 | selected only, every level | `where`, `orderBy`, `take`, `skip` in the statement |
| TypeScript, batched (the fallback below) | 1 per level per 1,000 parent keys | that + `BEGIN` + `ROLLBACK` | selected, plus keys and join fields | `where`, `orderBy` in SQL; `take`, `skip` in memory |
| Go `Load<Model><Relation>` | 1 per relation per 500 parent keys | 1 per call | every column | none: all related rows, by primary key |

None of them grows with `P` (no N+1): the batched plans read one level with
`IN (key, …)`. The batched TypeScript plan takes 5 statements and 6 round trips for
customer → orders → items plus a to-one card (`BEGIN`, one `SELECT` per level, `ROLLBACK`),
reads every related row of every parent and cuts `take` per parent in memory.

Prisma has the same two plans: one query per relation level with `IN (…)` (its default), and
`relationJoins`, which writes one statement with a `LATERAL` join and JSON aggregation per
relation. The TypeScript runtime writes the second kind of statement:

- Each relation is a correlated subquery in the select list, which PostgreSQL plans like
  a lateral join and runs per parent row after the parent's `ORDER BY` and `LIMIT`. A list
  aggregates with `json_agg(… ORDER BY …)`, empty as `[]`; with `take` or `skip` the slice is
  taken in an inner `ORDER BY … LIMIT … OFFSET`, which an index on the foreign key and the
  order serves. A to-one relation is `json_build_array(…)` of its first row, or NULL.
- Each row of a relation is a positional `json_build_array` of the selected columns, each cast
  to text, and of its own relations. The runtime reads each text by the field's schema type
  with the same parsers as a plain column, so 64-bit integers, decimals, microseconds, bytes,
  arrays and JSON decode to exactly what a plain read gives. Join and order columns are used
  inside the statement and are not sent back.
- Every value, `take` and `skip` included, is a bound parameter; every table, column and alias
  comes from the schema model.
- One statement is one snapshot, so the read opens no transaction. Row security
  applies to each subquery, so under `db.as` an include shows the rows the role may see.
- The batched plan stays for an executor without `textReader` and for a
  level the statement cannot carry: more than 100 fields and relations in one row (the
  argument limit of `json_build_array`), or a `File` field.

`clients/typescript/test/include.test.ts` checks the statement, the statement count, that the
two plans return identical records, selected columns, `where`/`orderBy`/`take`/`skip` inside
an include, empty and null relations, and row security under `as`.
`node clients/typescript/test/include.bench.ts` prints statements and median times of both
plans.

Run on 2026-12-09, Node 24.17, the database in Docker on the same machine (no network
latency, so this understates what each saved round trip is worth), 200 customers × 10 orders × 5
items, median of 30 runs, milliseconds. The batched plan reads 6 statements for every customer
because its 1,990 order keys need two `IN` lists for the items.

| Read | PostgreSQL 17.12, batched | joined | PostgreSQL 19.0, batched | joined |
| --- | ---: | ---: | ---: | ---: |
| 50 customers → orders → items | 5 st., 8.51 | 1 st., 6.77 | 5 st., 8.51 | 1 st., 6.47 |
| every customer → orders → items | 6 st., 30.48 | 1 st., 27.89 | 6 st., 30.02 | 1 st., 25.60 |
| 50 customers → latest 3 orders → items | 5 st., 7.11 | 1 st., 2.61 | 5 st., 6.83 | 1 st., 2.46 |
| the same, one selected column per level | 5 st., 5.45 | 1 st., 1.20 | 5 st., 5.08 | 1 st., 1.13 |
| one customer by key → orders → items | 5 st., 1.22 | 1 st., 0.43 | 5 st., 1.22 | 1 st., 0.42 |

A first version that read the aggregated JSON with the big-integer-aware parser and looked up
each value's type per row was slower than the batched plan on the two full trees (19.4 against
16.2 and 43.0 against 39.3 ms); the relation columns now arrive as text read by plain
`JSON.parse`, every leaf being a string, with each field's reader chosen once per read.

The Go loaders are batched and read every column: Go has no include tree to send as one
statement.

## Evidence

Run on 2026-12-08 against `postgres:17-alpine` (17.10) in Docker:

- `UDB_PG_URL=... cargo test -p udb`: the three demo schemas push and then plan nothing, their memory-only
  models as unlogged tables; renames keep rows; data loss is reported; a statement
  carrying a second command is refused; twelve wrongly shaped JSON documents are refused.
  Without `UDB_PG_URL` these tests print a notice and do nothing.
- `UDB_PG_URL=... node --test test/client.test.ts` in `clients/typescript`, on a database
  that `udb push crates/udb-schema/src/fixtures/shop.udb` created: the generated client's
  end-to-end test passes. The CI workflow gives `UDB_PG_URL` and `UDB_REDIS_URL` to the Rust
  tests only, and has not run on a hosted runner yet.
- Run on 2026-12-09 against `postgres:17-alpine` and `pgvector/pgvector:pg17`: the client and
  vector tests pass through each adapter, `UDB_TS_ADAPTER=node-postgres` and `postgres-js`
  under Node 24.17 and `UDB_TS_ADAPTER=bun bun test …` under Bun 1.4.0, and
  `examples/store/run.sh` prints `expected.txt` on Node, Bun and Go.
- Same day, after the Go client moved to `database/sql`: `go test ./...` in `clients/go` passes
  with `UDB_GO_DRIVER=pgx` (pgx v5.13 stdlib) and `UDB_GO_DRIVER=postgres` (lib/pq v1.12.3),
  including round trips of decimals, times of day, intervals, nested and NULL-holding arrays,
  timestamp, bytea and jsonb arrays, and declared types.
- Run on 2026-12-18 against `pgvector/pgvector:pg19` (PostgreSQL 19.0), Go 1.26.5 and Node
  24.17: `go test ./...` in `clients/go` with `UDB_GO_DRIVER=pgx` and `postgres` passes
  `TestAggregatesGroupsConditionsAndNestedCreatesOnPostgres` (aggregates, groups with
  `Having`, list and JSON conditions, nested creates all-or-nothing, inside `Tx` too),
  the client-checked rules of aggregates, groups and nested creates in
  `TestAsAppliesClientCheckedRules`, and `TestNestedCreatesFillCompositeAndNullableKeys` in
  `clients/go/relations`. `node --test test/client.test.ts test/list.test.ts` passes through
  node-postgres and postgres-js (list operators, `having`, `Int` and `Float` member
  filters). Not run then: the Citus, standby and Bun suites, and `examples/store/run.sh`.

- Run on 2026-12-12 against two `postgres:17` containers (17.12), a primary and a standby
  streaming from it through a physical slot: `UDB_PG_URL=... UDB_PG_REPLICA_URL=... cargo test
  -p udb --test cluster`. `udb cluster check` passes when the servers are as declared and
  exits 1, having changed nothing, for a missing standby, a missing slot, a differing
  parameter, an unknown parameter, a missing publication and a standby variable that names
  the primary; a push with a missing standby changes nothing and `--no-cluster` passes it; a
  superuser push applies `system`, `database`, a slot and a publication, records each step,
  and plans nothing the second time; a database owner without grants verifies `system`,
  is refused on a difference and applies the rest; `manage "verify"` changes nothing for a
  superuser; a role without `pg_monitor` is told so; `udb diff` prints the modes, the
  statements and what would refuse a push and changes nothing; `udb migrate deploy` applies
  the files, then the database setting and the publication, records them, does nothing the
  second time, and leaves the cluster alone with `--no-cluster`; a TypeScript client generated
  from a schema with a `cluster` block reads the role, the position, a declared parameter
  and a missing standby as drift (`clients/typescript/test/cluster.test.ts`); the Studio's
  Cluster panel was opened on the same servers and showed the standby, its slot and the
  two drift lines; with replay paused on the standby, a read after a write returns the write
  from the primary and, once replay resumes, reads and a read-only function return to the
  standby, in the TypeScript client (`test/route.test.ts`, which also proves over stand-in
  connections that no write reaches a standby) and in the Go client
  (`clients/go/routed`); a primary handed over as a standby is refused; on two servers
  (`UDB_PG_SUBSCRIBER_URL`, `UDB_PG_PUBLISHER_FROM_SUBSCRIBER`, `cargo test -p udb --test
  subscription`) a push creates the mirror tables without defaults or foreign keys, then the
  publication, then the subscription, rows written on the publisher arrive, the address is
  recorded as `env(NAME)`, the same push again does nothing, a model added to the
  publication and a column added to a mirror arrive after a refresh, and a role that may not
  create a subscription, or `manage "verify"`, refuses a missing one having changed
  nothing. Not run: a disabled subscription, a stopped apply worker, a member of
  `pg_create_subscription` that is not superuser, a dropped mirrored column, a `reader`
  endpoint, two standbys on a server, a standby over its `lag`, a standby that cancels a
  query; `db.Cluster` of the Go client against a server (its statement
  and its fields are held to the Rust definition by a unit test); a standby over its `lag`, a
  synchronous standby, a parameter that waits for a restart, `allow_alter_system` off, a
  role with a per-parameter `ALTER SYSTEM` grant, any managed host.

Also run on 2026-12-08, against `postgres:19-alpine` (19.0), `pgvector/pgvector:pg17` and
`pgvector/pgvector:pg19` (pgvector 0.8.7):

- The `udb` tests and the generated client's end-to-end test pass on 19.0.
- `UDB_PGVECTOR_URL=... cargo test -p udb` on pgvector 19: a vector schema pushes, plans
  nothing afterwards, answers a nearest-neighbor query, refuses a wrong dimension, and a
  metric change rebuilds only the index. On plain 19.0 the same push is refused and leaves
  no table.
- `UDB_PGVECTOR_URL=... node --test test/vector.test.ts` passes on pgvector 17 and 19.
- Not run: PostgreSQL 18, a remote server over TLS, CockroachDB, an index over real data
  sizes.
- Go client, 2026-12-08: `UDB_PGVECTOR_URL=... go test ./...` in `clients/go` passes on
  pgvector 17 and 19 against a database `udb push` gave the blog example; `go vet` and
  `gofmt -l` report nothing. A Rust test
  fails when the checked-in Go files no longer match the generator. CI runs no Go.
- Go relations, 2026-12-08: `UDB_PG_RELATIONS_URL=... go test ./relations/` passes on 17 and
  19 against a database `udb push` gave `clients/go/relations/relations.udb`: loaders over a
  self relation with a nullable key and over a composite key, and conditions across one, two
  and three tables.
- Loader keys: an earlier version matched relation keys by their quoted text, which prints
  every integer above 1,114,111 alike, so records with large ids received another record's
  related rows. Fixed on 2026-12-08; the relations test fails on the old runtime
  (`managers Eve Eve`) and passes on the fixed one, with a unit test over colliding shapes.
- Routines, 2026-12-08, on 17.10 and 19.0: `UDB_PG_URL=... cargo test -p udb` pushes a
  schema with a function, three procedures and three triggers and then plans nothing;
  triggers are observed firing on insert, update and delete; a raised message arrives as
  written (with a `%` in it); a parameter named like a column is the parameter; a body change
  plans two statements and no trigger change; a signature change drops the old function and
  leaves one; removing a trigger drops it with its function; removing a procedure needs
  `--prune`; a hand-made function is untouched. A further test puts `evil.upper(varchar)`
  first on the session's path: an unpinned query returns `pwned`, the generated function
  the built-in result; with the pin removed the same test fails.
- Store example, 2026-12-08: `examples/store/run.sh` on the default database of
  `pgvector/pgvector:pg19` (which already held the vector extension and an unrelated table
  from an earlier test) pushes 59 statements, generates both clients from the generator
  blocks, and both programs print `expected.txt`. On a new, empty database of
  `pgvector/pgvector:pg17` it pushes 60 statements (the extension included) with the same
  result, and regenerating leaves the checked-in clients unchanged. A Rust test fails when the checked-in store clients
  drift from the generators. CI runs neither Node nor Go nor PostgreSQL.
- Imports, plugins and other keys, 2026-12-08, on 17.10 and 19.0: `cargo test -p udb`
  pushes a schema importing `udb:crypto` with `@default(nanoid())` and
  `@default(objectId())`: pgcrypto is enabled first, the default functions are created
  before the table, inserted rows get a 21-character nanoid and a 24-digit objectId whose
  first 8 digits are the current second, a range loop sums correctly, and a re-push plans
  nothing. A `[key] Text` type admits other text keys and refuses six wrong documents.
  `examples/store` (now importing `types.udb` and `udb:crypto`) pushes 67 statements to a
  new database on pgvector 17 and on pgvector 19 and both programs print `expected.txt`.
