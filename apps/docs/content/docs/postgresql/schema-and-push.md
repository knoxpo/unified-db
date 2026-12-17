# Schema and push

`udb diff` prints the SQL that would make a PostgreSQL database match the schema file, and `udb push` runs it in one transaction per datasource and records it. `udb migrate` does the same work through reviewed SQL files.

## How a push works

1. **Lower the schema.** Each `postgresql` datasource of the schema, with the models placed in it, becomes a description of what the database should hold: schemas, extensions, enum types, tables with their columns, keys, checks and indexes, functions and triggers, roles and policies.
2. **Read the database** into the same shape, from the PostgreSQL catalogs.
3. **Plan the difference** as a list of SQL statements, with a list of the changes that can lose data.
4. **Run the plan** in one transaction, one statement at a time, and insert one row into `public._udb_migrations` in the same transaction.

::figure push

Nothing is remembered between pushes except what is in the database. A push compares the file with the live catalogs every time, so a push of an unchanged file plans nothing and prints `already up to date`.

```sh
udb diff schema.udb     # print the statements; change nothing
udb push schema.udb     # run them
```

A push that changed something ends with `applied N statements`, counting the statements it ran.

Each statement is sent on its own through the extended query protocol, which refuses a string that holds more than one command. Text that comes from the schema file, such as a `@@check` expression, therefore cannot carry a second statement past the plan's data-loss report.

If any statement fails, the transaction rolls back: the database is as it was, and no row is recorded. The error is PostgreSQL's own message.

### Several datasources

Each datasource is its own database, with its own connection, its own transaction and its own `_udb_migrations`. The output names each one:

```text
-- datasource store
applied N statements
-- datasource identity
applied N statements
```

There is no transaction across datasources. If a later datasource fails, the earlier ones stay applied. A datasource that subscribes to another's publication is pushed first (see [Replication](/docs/postgresql/replication)); Redis datasources are pushed after the PostgreSQL ones. `--datasource NAME` pushes one.

## What is read from the database

Introspection reads only what a schema file can describe, and skips what it should not touch:

- Tables and partitioned tables in every schema except `pg_*` and `information_schema`, unless an extension owns them. Partitions are read as part of their table, not as tables.
- Columns with their type, nullability and default; primary keys, foreign keys and check constraints; every index that is not a primary key's.
- Enum types in `public`.
- Installed extensions and existing schemas.
- **Functions and triggers only when their comment starts with `udb:`.** Extensions and people put many functions in `public`; one without the marker is never read, changed or dropped.
- Roles, policies and privileges: see [Access rules](/docs/postgresql/access-rules).
- With the `citus` extension installed, how each table is distributed.
- The server's date in UTC, which places range partitions.

`_udb_migrations` and `_udb_migration_history` are left out of every plan.

A plain index is compared by its columns. An index on an expression (`@@jsonIndex`, `@@search`, `@@vectorIndex`) is compared by a comment: PostgreSQL rewrites expressions when it stores them, so `udb` writes the definition it asked for as the index's comment and reads that back.

## What a plan does, in order

1. Drop policies that changed. If anything else in the plan changes, every managed policy is dropped here and made again at the end, so a policy never blocks an `ALTER COLUMN` or the replacement of a function it calls.
2. `CREATE SCHEMA`, `CREATE EXTENSION IF NOT EXISTS`, new enum types and new enum values.
3. Renames: `@@was` is `ALTER TABLE … RENAME TO`, `@was` is `RENAME COLUMN`. Rows are kept.
4. On tables that stay: drop foreign keys, checks, indexes and managed triggers the file no longer has, or has differently.
5. Drop functions whose parameters, result or kind changed.
6. Create the functions that column defaults call.
7. Create new tables and partitions; on existing tables add, alter and drop columns, switch `LOGGED` and `UNLOGGED`, replace the primary key.
8. With `--prune`, drop tables the file does not declare.
9. Create or replace the other functions.
10. Create new indexes and checks.
11. With Citus, distribute new tables.
12. Add foreign keys, once every table and unique index they point at exists.
13. Create triggers.
14. With `--prune`, drop enum types the file does not declare.
15. Roles and memberships, privileges, row-level security, policies.

### What push owns on a table

On a table the schema declares, the file is the whole truth about its columns, primary key, foreign keys, check constraints and indexes. One of those made by hand, on a table the schema declares, is dropped by the next push. A dropped column is reported as data loss; a dropped index or constraint is not.

What push leaves alone: functions and triggers without the `udb:` comment, policies and roles `udb` did not make, and tables the schema does not declare. Such a table is a note, not a change:

```text
note: table "public"."scratch" is not in the schema file; --prune drops it
```

Indexes are created with plain `CREATE INDEX`, inside the transaction. There is no `CONCURRENTLY`: building an index on a large table blocks writes to it until the push commits.

## Data loss

A plan lists the changes that can discard stored data. `diff` prints them on standard error; `push` refuses to run them without `--accept-data-loss`:

```text
this push can lose data; pass --accept-data-loss to run it:
  drop column orders.note
  change products.price from bigint to numeric(10,2)
```

| Change | Reported as data loss |
| --- | --- |
| a column removed from a model | yes: `drop column <table>.<column>` |
| a column's type changed, **including a widening one** | yes: `change <table>.<column> from <old> to <new>`, run as `ALTER COLUMN … TYPE … USING column::type` |
| a table dropped by `--prune` | yes: `drop table …` |
| a range partition older than `keep`, dropped by `udb partitions` | yes |
| a function, procedure or trigger replaced or dropped | no: the flag covers stored data, not what a routine does when it runs |
| an index, check or foreign key dropped | no |
| an enum type dropped by `--prune` | no |

A rename declared with `@was` or `@@was` is not a drop and loses nothing. Without it, a renamed field is a dropped column and a new one.

Two flags, two different consents:

- `--accept-data-loss` lets a push run the changes listed above.
- `--prune` also removes what the database has and the file does not: tables, enum types, functions and procedures. A table dropped by `--prune` still needs `--accept-data-loss`.

`udb diff` never plans a prune. It prints `--prune drops it` notes instead, so the statements `push --prune` would add are not shown.

Changes PostgreSQL may refuse are not predicted: making a column required while rows hold `NULL`, or adding a required column without a default to a table with rows. The server's error rolls the push back.

## Refused changes

These would rewrite or move rows in a way push does not do. Each is refused with a message and nothing is changed:

- Removing or reordering the values of an enum.
- Changing a table between partitioned and not, or changing its partition key or kind.
- Changing or removing a list partition's values or the hash partition count.
- Sharding an existing table, changing its shard key, or making it plain again.
- A table in `public` that has the name of a `@@tenant` table.
- A default function that declares rows of a table the same push creates: push the table first, then the default.
- A role of the schema's name that exists and was not made by `udb`.

## The record

Every push that changes something inserts one row into `public._udb_migrations`, inside its transaction:

```sql
CREATE TABLE IF NOT EXISTS public._udb_migrations (
  id bigserial PRIMARY KEY,
  applied_at timestamptz NOT NULL DEFAULT now(),
  sql text NOT NULL,
  schema text NOT NULL
)
```

`sql` holds the statements that ran, joined by `;`. `schema` holds the text of the schema file named on the command line. For a schema split over several files, that is the root file alone: the files it imports are not recorded.

`udb partitions` records what it ran in the same table. A step of a `cluster` block that cannot run in a transaction gets a row of its own. A push that plans nothing records nothing.

The table is a log. `udb` writes it and never reads it to decide anything; a schema file cannot declare a model with that table name, and no plan touches it.

## Indexes

| Schema | Statement |
| --- | --- |
| `@unique`, `@@unique([a, b])` | `CREATE UNIQUE INDEX "<table>_<columns>_key" ON … ("a", "b")` |
| `@@index([a], name: "n")` | `CREATE INDEX "n" ON … ("a")` |
| `@@jsonIndex(specs, "$.weightG", type: Int, name: "products_weight")` | `CREATE INDEX "products_weight" ON "public"."products" USING btree ((JSON_VALUE("specs", '$.weightG' RETURNING bigint)))` |
| `@@search(name: "product_text", …)` | `CREATE INDEX "product_text" ON … USING gin ((…tsvector expression…))` |
| `@@vectorIndex(embedding, metric: cosine, name: "products_embedding")` | `CREATE INDEX "products_embedding" ON … USING hnsw ("embedding" vector_cosine_ops)` |

An index whose definition changes is dropped and created again. Search and vector indexes, and the queries that use them, are in [Search, vectors and edges](/docs/postgresql/search-vectors-and-edges).

## Checks

`@@check("price >= 0 AND stock >= 0")` becomes

```sql
ALTER TABLE "public"."products" ADD CONSTRAINT "products_chk_<hash>" CHECK (price >= 0 AND stock >= 0)
```

The text is SQL, passed as written, so it names columns, not fields: the store's `Supplies` model checks `lead_days > 0`, the column of its `leadDays` field. The constraint's name ends in a hash of the expression, so a changed expression is a new constraint: the old one is dropped and the new one added, and PostgreSQL validates every existing row.

The shape check of a declared `type` column is a check constraint of the same kind; see [PostgreSQL](/docs/postgresql).

## Partitions

`@@partition` makes the table `PARTITION BY RANGE`, `LIST` or `HASH` on one column. The primary key and every unique index must include that field, since PostgreSQL keeps keys unique per partition; the schema is refused otherwise.

```udb
model StockEvent in store {
  id        Uuid      @default(uuid())
  productId Int       @map("product_id")
  delta     Int
  at        Timestamp @default(now())

  @@id([id, at])
  @@map("stock_events")
  @@partition(range: at, every: month, ahead: 3, keep: 24)
}
```

| Kind | Partitions a push makes |
| --- | --- |
| `range`, `every: day \| month \| year` | `<table>_default`, and one for the current period and each of the `ahead` next ones: `stock_events_p2026_12`, `stock_events_p2027_01`, … (`_p2026_12_17` by day, `_p2026` by year) |
| `list` | `<table>_default`, and `<table>_<group>` for each group of values |
| `hash`, `count: n` | `<table>_h0` … `<table>_h<n-1>` |

Pushed on 17 December 2026, the store's table gets:

```sql
CREATE TABLE "public"."stock_events" (
  "id" uuid NOT NULL DEFAULT gen_random_uuid(),
  "product_id" bigint NOT NULL,
  "delta" bigint NOT NULL,
  "at" timestamp with time zone NOT NULL DEFAULT now(),
  PRIMARY KEY ("id", "at")
) PARTITION BY RANGE ("at");
CREATE TABLE "public"."stock_events_default" PARTITION OF "public"."stock_events" DEFAULT;
CREATE TABLE "public"."stock_events_p2026_12" PARTITION OF "public"."stock_events" FOR VALUES FROM ('2026-12-01 00:00:00+00') TO ('2027-01-01 00:00:00+00');
```

and three more months after it.

- Range bounds follow the server's date in UTC.
- A push only adds range partitions. It never drops one.
- `udb partitions schema.udb` makes the partitions the date now needs. It is safe to run again and again, for example from cron.
- `udb partitions schema.udb --accept-data-loss` also detaches and drops range partitions more than `keep` periods old. Without the flag it lists them: `kept until --accept-data-loss: drop partition "public"."stock_events_p2024_11" and its rows`.
- Only partitions with the names above are considered. One made by hand under another name is left alone.
- A row whose period has no partition lands in the default partition. Creating a partition for a period whose rows already sit in the default partition fails with PostgreSQL's own message, so keep `ahead` above zero and run `udb partitions` on a schedule.

Because the SQL of a range-partitioned table depends on the date, migration files refuse such a model.

## Tenants

A `@@tenant` model has one table per tenant, in a schema named `t_<tenant>`. Models without it are shared and live once, in `public` or their `@@namespace`.

```udb
model Team {
  id   Int  @id
  name Text
}

model Note {
  id     Int  @id
  teamId Int
  body   Text
  team   Team @relation(fields: [teamId], references: [id], onDelete: Cascade)

  @@tenant
}
```

```sh
udb push schema.udb                  # the shared tables only: Team
udb push schema.udb --tenant acme    # the shared tables, and acme's Note in schema t_acme
udb push schema.udb --all-tenants    # the shared tables and every existing tenant, one transaction
udb tenants --url "$DATABASE_URL"    # acme
```

- A tenant name is 1 to 40 lowercase letters, digits and underscores, starting with a letter.
- `--tenant NAME` creates the schema `t_NAME` on first use. There is no separate command to create a tenant.
- `--all-tenants` covers every schema whose name starts with `t_`. Each tenant is planned against the database as the earlier ones left it, so a shared change runs once and a tenant change runs in each tenant, all in one transaction.
- `udb tenants` lists those schemas. It reads `--url` or `DATABASE_URL`, not a schema file.
- A foreign key from a tenant table to a shared table points at the shared table; one between two tenant tables stays inside the tenant's schema.
- A plan never looks at a tenant schema it was not asked about. `--prune` for one tenant leaves the others alone.
- `diff` and `partitions` take the same two options.
- Routines cannot use a tenant model: a routine lives in `public` and names one table per model.
- Migration files refuse `@@tenant` models: one file cannot name every tenant's schema.

Clients choose the tenant when they connect; they then name the table without a schema and PostgreSQL finds it through the `search_path`. That is why a push refuses while `public` has a table with a tenant table's name: a connection without a tenant would read it.

## Shards

`@@shard(key: field)` and `@@shard(reference)` need the Citus extension. A push creates the extension, creates the tables, then runs `create_reference_table` and `create_distributed_table` before any foreign key is added. Every plan that touches a sharded table starts with `SET LOCAL citus.multi_shard_modify_mode TO 'sequential'`, so the whole push still runs as one transaction.

Triggers on a sharded model are refused when the schema is read, and so are migration files. This has been tested on a single Citus node holding every shard, not on a cluster with worker nodes.

## Migration files

`push` makes one database match the file, whatever it held before. `migrate` writes each change to a file first, so the same reviewed SQL reaches every database in the same order.

```text
schema.udb
migrations/
  store/                                    one directory per datasource; "default" without one
    migration_lock.toml                     provider = "postgresql"
    20261217093000_add_orders/migration.sql
```

A `migration.sql` holds statements separated by a line `--> statement-breakpoint`. Each piece is sent alone, as a push sends its statements. The file is yours to edit before it is applied.

| Command | What it does |
| --- | --- |
| `udb migrate dev [--name NAME] [--create-only] [--accept-data-loss]` | applies the pending files, then writes the next one and applies it |
| `udb migrate deploy` | applies the files the database has not seen, in name order |
| `udb migrate status` | lists each migration and where it stands; exits 1 unless all are applied and unchanged |
| `udb migrate resolve --applied NAME` | records a migration as applied without running it |
| `udb migrate resolve --rolled-back NAME` | forgets that it was applied, so it runs again |
| `udb migrate reset --accept-data-loss` | drops every schema in the database and applies every file, in one transaction |

### How `migrate dev` plans

`dev` does not compare the schema with your development database. It creates an empty shadow database named `udb_shadow_<n>` on the same server, replays every migration file into it, and plans from that database to the schema file. The new migration follows from the files alone, so it is the same whatever your development database happens to hold. The shadow database is dropped afterwards, also when the command fails. The login needs to be allowed to create a database.

```sh
udb migrate dev schema.udb --name add_orders
```

It prints the file it wrote and that it applied it:

```text
wrote migrations/store/20261217093000_add_orders/migration.sql
applied 20261217093000_add_orders
```

- The name is 1 to 60 lowercase letters, digits and underscores; without `--name` it is `migration`. The timestamp is the server's clock in UTC.
- A migration that can lose data is refused without `--accept-data-loss`. With it, the file starts with `-- data loss:` comment lines.
- The plan is made as `--prune` would make it: a table the files built and the schema no longer declares is dropped.
- `--create-only` writes the file and stops, so you can edit it.
- After applying, `dev` compares the development database with the schema. A difference means the database was changed outside the files, and is reported as a warning.
- `CREATE ROLE` is written inside a `DO` block that ignores `duplicate_object`. Roles belong to the whole server, so a second database there replays the same file and meets the role already.

### How a migration is applied

A migration file and its row in `public._udb_migration_history` are one transaction: a file that fails leaves neither. The row holds the file's name and the SHA-256 of its text.

`status` compares the files with that table:

| State | Meaning |
| --- | --- |
| `applied` | in the history, and the file is unchanged |
| `pending` | not in the history |
| `modified since it was applied` | the file's checksum no longer matches |
| `applied, and its file is missing` | in the history, with no file |
| `not applied, and older than an applied migration` | a file that sorts before one already applied |

`dev` and `deploy` refuse to run past the last three states: restore the files, or on a development database run `migrate reset`.

### Limits of migration files

- `@@tenant`, range-partitioned and `@@shard` models are refused. Use `push` for a schema that has them.
- `migrate dev` refuses a server with the Citus extension: a shadow database has no workers.
- There are no down migrations.
- Two migrations cannot be written within the same second.
- The shadow database is always on the same server. There is no option to put it elsewhere.
- A `cluster` block is not written into migration files. `migrate deploy` applies it from the schema file, as a push does; see [Replication](/docs/postgresql/replication).
- Nothing stops a `push` to a database that has migration files. `migrate dev` then reports the difference.

## Push or migrate

| | `push` | `migrate` |
| --- | --- | --- |
| Plans from | the live database | the migration files, replayed into a shadow database |
| What reaches production | whatever the diff is on that day, on that database | the same files, in the same order, everywhere |
| Review | `udb diff` before the push | the SQL file, in version control |
| Record | `_udb_migrations`: the SQL and the schema text | `_udb_migration_history`: name and checksum per file |
| Tenants, range partitions, Citus | yes | refused |
| Needs | a login that owns the tables | that, and the right to create a database for `dev` |

Use `push` while a schema is still moving, for a database you can rebuild, and for any schema with tenants, range partitions or shards. Use `migrate` when several databases must receive exactly the same changes and someone should read the SQL first.

To move a pushed database onto files: `udb migrate dev --create-only`, which writes the whole schema as the first migration, then `udb migrate resolve --applied NAME` on the database that already has it.

The full list of flags is in the [CLI reference](/docs/cli).
