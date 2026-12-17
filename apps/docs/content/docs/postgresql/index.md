# PostgreSQL

A `postgresql` datasource is a PostgreSQL database, version 17 or later, that `udb` makes match the schema file: tables, indexes, checks, roles and row-level security, PL/pgSQL functions and triggers, and, when asked, replication. This page says what each part of a schema becomes on the server; the pages after it follow one command or feature at a time.

Unified DB is experimental. The SQL shown on these pages is what the current code writes, and it can change.

## Versions

- **17 or later.** `udb` asks the server for `server_version_num` when it connects. An older server is refused before anything is read: `PostgreSQL 17 or later is required; the server is 16`.
- **The versions the datasource lists.** `version "17"` or `version "17, 19"` in the datasource block admits those major versions only. Another one is refused: ``the server is PostgreSQL 18; the schema's datasource `db` is for version 17, 19 only``. A version below 17 is refused when the schema is read: ``version `16`: list PostgreSQL major versions, 17 or later, such as "17, 19"``. Without `version`, any server from 17 up is accepted.
- **One dialect for every version.** The version is a gate, not a switch: the code has no statement that differs between 17 and 19. The store example runs its `identity` datasource on 17 and its `store` datasource on 19 from the same language.

```udb
datasource store {
  provider "postgresql"
  version  "19"
  url      env("STORE_DATABASE_URL")
}
```

A datasource block takes `provider`, `version`, `url`, `rules`, `outbox` and `cluster`. `rules` is covered in [Access rules](/docs/postgresql/access-rules), `cluster` in [Replication](/docs/postgresql/replication); the block itself in [Datasources](/docs/language/datasources).

## How the engine is chosen

`provider "postgresql"` picks two things inside `udb`, and nothing else does:

- **What the language may ask of PostgreSQL**, without a connection. One table of capabilities per engine decides what `udb validate`, the editor and every generator accept. A model that uses something its datasource lacks is refused when the schema is read, in the same words everywhere: ``model `Session`: @@ttl is not supported on datasource `store` (postgresql)``.
- **What the commands do with a live server**: check its version, read its statistics, print a diff, push. For PostgreSQL a push is one transaction; for Redis it is a list of repeatable steps (see [Redis](/docs/redis)).

What a `postgresql` datasource supports:

| Supported | Not supported |
| --- | --- |
| relations, `@edge` and traversals | `@@ttl` |
| `@unique`, `@@index`, `@@jsonIndex`, `@@vectorIndex`, `@@search` | `@@paging` |
| `@@partition`, `@@tenant`, `@@shard` | `outbox` on the datasource |
| `@@allow`, `policy`, `@deny` | `chunk` loops in a routine |
| `@@check`, `@default`, `@was`, `@@was` | `File` columns |
| `@@namespace`, `@@storage(MemoryOnly)` | |
| `Vector(n)` columns, columns of a declared `type` | |
| a primary key of several fields | |
| functions, procedures, triggers, actions | |
| a `cluster` block | |

`udb validate` also lowers each PostgreSQL datasource to its tables, so what PostgreSQL cannot hold exactly is refused offline too: a `File` column, a `@@search` with BM25 parameters, a name longer than 63 bytes. Beyond that PostgreSQL itself is the checker: `udb` does not predict everything the server would refuse in a model or a routine. A push that the server rejects fails with the server's own message and changes nothing.

A relation, an edge, a rule's condition and a routine stay inside one datasource. `Account.customerId` in the store's `identity` database holds the id of a `Customer` in `store`; no foreign key reaches across, and nothing checks it.

## What a model becomes

A model is one table. Its name is the model's name, or the name `@@map` gives; a field is a column named after the field, or after `@map`. Tables go in the schema `public` unless the model says `@@namespace`.

```udb
model Order in store {
  id         Int         @id
  customerId Int         @map("customer_id")
  status     OrderStatus @default(pending)
  total      Int         @default(0)
  ref        Text        @default(objectId())
  placedAt   Timestamp   @default(now()) @map("placed_at")
  customer   Customer    @relation(fields: [customerId], references: [id], onDelete: Cascade)
  items      OrderItem[]

  @@map("orders")
  @@index([customerId], name: "orders_customer")
}
```

That model is the table `"public"."orders"` with six columns, the primary key `("id")`, the index `"orders_customer"` and the foreign key `"orders_customer_id_fkey"` to `"public"."customers" ("id") ON DELETE CASCADE`. The relation fields `customer` and `items` are not columns.

### Types

| Schema type | PostgreSQL type |
| --- | --- |
| `Bool` | `boolean` |
| `Int` | `bigint` |
| `Float` | `double precision` |
| `Decimal(p, s)` | `numeric(p,s)` |
| `Text` | `text` |
| `Varchar(n)` | `character varying(n)` |
| `Bytes` | `bytea` |
| `Uuid` | `uuid` |
| `Timestamp`, `Timestamp(p)` | `timestamp with time zone`, `timestamp(p) with time zone` |
| `Date` | `date` |
| `Time`, `Time(p)` | `time without time zone`, `time(p) without time zone` |
| `Interval` | `interval` |
| `Json` | `jsonb` |
| a declared `type`, and a list of one | `jsonb`, with a `CHECK` on its shape |
| an `enum` | an enum type of that name in `public` |
| `Vector(n)` | `vector(n)` of the pgvector extension |
| `T[]` | `T[]`; a list of lists is the same PostgreSQL type |
| `File` | refused: `File columns are not supported on PostgreSQL` |

A field without `?` is `NOT NULL`.

### Defaults

| Schema | Column default |
| --- | --- |
| `@default(uuid())` | `gen_random_uuid()` |
| `@default(now())` | `now()` |
| `@default(name())`, a function of the schema | `"public"."name"()` |
| a literal: boolean, integer, finite float, decimal, text, JSON | the literal |

A function a default calls is created before the tables of the same push. In the store, `Order.ref` is `@default(objectId())`, a function the built-in `udb:crypto` plugin defines in the schema language; it calls pgcrypto.

### Enums

An `enum` is `CREATE TYPE "public"."OrderStatus" AS ENUM ('pending', 'paid', 'cancelled')`. Enum types are always in `public`, whatever the namespace of the models that use them, and a datasource gets only the enums its models use. A value added to the schema is added in place, in its position (`ALTER TYPE … ADD VALUE 'b' BEFORE 'c'`). Removing or reordering values is refused.

### Declared types and JSON

A `type` is not a PostgreSQL composite type. A column of a declared type is `jsonb`, and the table gets a `CHECK` constraint that holds only for a value of the declared shape:

```udb
type Specs {
  weightG     Int   @min(1)
  color       Text?
  [attribute] Text
}
```

The constraint is a jsonpath predicate. For `Product.specs` it says: the value is an object; `weightG` exists and is a whole number of at least 1; `color` is absent, `null` or a string; every other key holds a string. Without the `[attribute] Text` line, a key the type does not declare is refused. PostgreSQL enforces it whoever writes the row. The store prints the server's own message when a product is created with `weightG: 0`:

```text
bad specs: new row for relation "products" violates check constraint "products_chk_98c2304d"
```

The members of a declared type may be `Bool`, `Int`, `Float`, `Text`, `Json`, an enum, another declared type, or lists of these. A plain `Json` column has no check.

### Keys, relations and edges

- `@id` and `@@id([a, b])` are the table's `PRIMARY KEY`.
- `@unique` and `@@unique([a, b])` are unique indexes named `<table>_<columns>_key`, such as `"customers_email_key"`.
- The side of a `@relation` that names `fields` gets a foreign key `<table>_<columns>_fkey` with `ON DELETE RESTRICT`, `CASCADE` or `SET NULL`.
- An edge model is a table with two foreign keys, one for each `@edge(from, …)` and `@edge(to, …)` end, pointing at the primary keys of the models at its ends. Traversal fields such as `Customer.following` are not columns; clients walk the edge table with a recursive query. See [Search, vectors and edges](/docs/postgresql/search-vectors-and-edges).

### Storage

| Schema | PostgreSQL |
| --- | --- |
| `@@namespace("name")` | the table lives in schema `name`, which a push creates |
| `@@storage(MemoryOnly)` | an `UNLOGGED` table |
| `@@partition(…)` | `PARTITION BY RANGE`, `LIST` or `HASH`, with its partitions |
| `@@tenant` | one copy of the table in each tenant's schema `t_<tenant>` |
| `@@shard(key: f)`, `@@shard(reference)` | a Citus distributed or reference table |

`@@storage(MemoryOnly)` is not memory only on PostgreSQL. An unlogged table skips the write-ahead log, is emptied after a crash and does not exist on a standby, but its rows are still written to data files.

Partitions, tenants and shards are covered in [Schema and push](/docs/postgresql/schema-and-push).

### Names

PostgreSQL cuts identifiers at 63 bytes, and a cut name would never match the schema again. A table, column, index, constraint, routine or role name longer than that is refused: `name … is longer than PostgreSQL's 63 bytes`. Policy names are the exception: a long one is shortened to a prefix and a hash. Index names share one namespace per schema, so the same index name on two tables of one schema is refused.

Every identifier `udb` writes is quoted, so names keep their case. Call the store's function from SQL as `"orderTotal"`, not `orderTotal`.

## Connecting

A connection URL comes from the environment and is never written to a generated file, a log or the Studio's browser.

1. `--url URL` on the command line.
2. Otherwise the variable the datasource names with `url env("NAME")`.
3. Otherwise `DATABASE_URL`, for a schema with one datasource or none.

A schema with several datasources needs `url env("NAME")` on each: `DATABASE_URL` would name none of them in particular. `--datasource NAME` limits a command to one, and `--url` needs it when the schema has several.

```sh
STORE_DATABASE_URL=postgres://postgres:example@127.0.0.1:55460/postgres udb diff schema.udb --datasource store
```

`udb` connects with TLS when the server offers it, and verifies the server against the system's root certificates. `sslmode=require` in the URL refuses a plaintext connection.

The login that pushes becomes the owner of the tables it makes. It needs to create tables and functions, and, for a schema with roles, to create roles. Rows are not restricted for that login; see [Access rules](/docs/postgresql/access-rules).

## Optional extensions

A push asks for an extension only when the schema needs it, with `CREATE EXTENSION IF NOT EXISTS`. On a server that does not have the extension PostgreSQL refuses, with its own message, and nothing is applied.

| Extension | Asked for when | Used for |
| --- | --- | --- |
| `vector` (pgvector) | a model has a `Vector(n)` column | the column type, HNSW indexes, nearest-neighbour queries |
| `pgcrypto` | a routine calls `randomBytes`, as the `udb:crypto` plugin's `nanoid()` and `objectId()` do | `public.gen_random_bytes`; created `WITH SCHEMA "public"` |
| `citus` | a model has `@@shard` | distributed and reference tables |
| `pg_stat_statements` | never created by `udb` | `udb stats` lists the slowest statements when it is installed |

Routines call pgcrypto as `public.gen_random_bytes`. A server where pgcrypto is already installed in another schema is not supported: those routines fail when they run.

## `udb info`

`udb info` connects to one server and prints two lines: its version, and whether the `vector` extension can be created there. They have this form:

```sh
udb info --url postgres://postgres:example@127.0.0.1:55460/postgres
```

```text
PostgreSQL 19.0
vector extension available: true
```

The second line reads `pg_available_extensions`: `true` means pgvector is installed on the server's machine, not that it is created in this database. `info` takes no schema file; it reads `--url`, else `DATABASE_URL`. It refuses a server older than 17 like every other command. It reports nothing about pgcrypto, Citus or `pg_stat_statements`.

## What `udb` keeps in the database

| Object | What it is |
| --- | --- |
| `public._udb_migrations` | one row per push, and one per cluster step made outside a push's transaction: the SQL and the schema file's text |
| `public._udb_migration_history` | one row per applied migration file: its name and checksum |
| `public._udb_outbox` | the Redis writes an action queued, until they are made; pushed only with a schema whose actions write a Redis model |
| `public._udb_outbox_counter` | one row, the version counter for a Redis datasource with `outbox "counter"` |
| a comment starting `udb:` | on each role, policy, function, trigger and publication `udb` made |

A model cannot take one of those four table names. The comments are how `udb` knows what is its own: a function, trigger, policy, role or publication without the marker was made by someone else and is never changed or dropped.

## Pages in this guide

- [Schema and push](/docs/postgresql/schema-and-push): `diff`, `push`, data loss, the record of each push, partitions, tenants, shards, and migration files.
- [Access rules](/docs/postgresql/access-rules): roles, grants and row-level security.
- [Functions and triggers](/docs/postgresql/functions-and-triggers): what a `fn` becomes in PL/pgSQL.
- [Search, vectors and edges](/docs/postgresql/search-vectors-and-edges): full-text, JSON and vector indexes, and graph traversal.
- [Replication](/docs/postgresql/replication): `cluster` blocks, standbys, logical replication and read routing.
- [The store example](/docs/postgresql/store-example): all of it, run end to end.
