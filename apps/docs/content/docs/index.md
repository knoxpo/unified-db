# Introduction

Unified DB (UDB) is an experimental schema language and command line, `udb`, over PostgreSQL and Redis. One `.udb` file describes the models, access rules and logic of the databases an application uses; `udb` checks it, makes each database match it, and generates typed TypeScript and Go clients.

It is not a production-ready release. Formats, commands and generated code may change without a migration path.

::figure overview

## What it is

- **A schema language.** A `.udb` file declares `datasource` blocks (which servers), `model` blocks (tables in PostgreSQL, hashes in Redis), enums and JSON shapes, roles and access rules, and logic written as `fn`: functions, procedures, triggers and actions. See [the language](/docs/language).
- **A command line.** `udb` reads the file and does the work: validate, diff, push, migration files, partitions, client generation, statistics and a local Studio. See [the CLI reference](/docs/cli).
- **Generated clients.** `udb generate` writes a typed client for TypeScript, Go or Rust into your project, together with the runtime it runs on. No client package is installed. See [clients](/docs/clients).

There is no server of its own and no query engine: the data lives in PostgreSQL and Redis, and the generated clients talk to them with ordinary drivers.

## A schema file

This is a cut-down piece of the `examples/store` schema: one PostgreSQL datasource, one Redis datasource, a model in each, and a procedure.

```udb
datasource store {
  provider "postgresql"
  version  "17"
  url      env("STORE_DATABASE_URL")
}

datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}

// Prices are whole cents.
model Product in store {
  id    Int  @id
  sku   Text @unique
  name  Text
  price Int
  stock Int

  @@map("products")
  @@check("price >= 0 AND stock >= 0")
}

// A product as last shown, rebuilt from the store after five minutes.
model ProductCache in tasks {
  productId Int    @id
  name      Text
  price     Int
  tags      Text[]

  @@map("product")
  @@ttl(300)
}

// Adds stock. A non-positive amount is refused.
@procedure
fn restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise("restock amount must be positive")
  }
  update(Product, { id: productId }, (product) => { stock: product.stock + amount })
}
```

## What `udb` does with it

| Command | What happens |
| --- | --- |
| `udb validate` | Checks the file for every datasource without connecting. |
| `udb diff` | Prints the SQL (PostgreSQL) or the steps (Redis) a push would run. Changes nothing. |
| `udb push` | Makes each datasource match the file. PostgreSQL: one transaction per datasource, recorded in `public._udb_migrations`. Redis: steps that are each safe to run again, recorded last in `udb:meta`. |
| `udb migrate dev` / `deploy` | The same change as SQL files under `migrations/`, applied one transaction per file. PostgreSQL only. |
| `udb generate` | Writes the clients and diagrams the file's `generator` blocks name. |
| `udb explain` | Shows what a routine becomes: its call, its statements, the SQL or Lua that push loads. |
| `udb stats`, `udb studio` | Reads each server's own counters; opens a local web interface on the data. |

A push that can lose data (a dropped column, a changed column type, a dropped table with `--prune`) stops unless `--accept-data-loss` is passed. Constructs a backend cannot honor exactly are rejected at the schema position, not approximated.

Connection URLs come from the environment (`url env("NAME")` in the datasource block, `--url`, or `DATABASE_URL`). They are never written to generated files.

## Supported servers

| Server | Requirement |
| --- | --- |
| PostgreSQL | 17 or later. An older server is refused when it is connected to. |
| Redis | 7 or later, with Redis Functions (`FUNCTION`). One server: a Redis Cluster is refused. |

A datasource's `version` lists the major versions it may be applied to; a server of another major version is refused before anything changes.

## Limits

- Experimental: formats, commands and generated code may change.
- Clients are generated for TypeScript, Go and Rust only. The three do not offer the same things: see the [feature table](/docs/clients#feature-table).
- The Rust crates `udb` and `udb-schema` are not on crates.io; they are used by git or from a checkout.
- Migration files (`udb migrate`) cover PostgreSQL only, and refuse `@@tenant`, range-partitioned and `@@shard` models: those go through `udb push`.
- There is no `udb pull` (database to schema file) and there are no down migrations.
- A push to several datasources is not one transaction: each datasource has its own, in the order the schema declares them, and a later one failing leaves the earlier ones applied.
- An action that writes PostgreSQL and Redis is not one transaction either: PostgreSQL commits first and the Redis writes are queued in an outbox and made afterwards.
- The Studio serves `127.0.0.1` only and has no sign-in. Any program on the machine can use it while it runs.
- `udb stats` reports the server's own counters. The host's CPU, memory and disk are not visible to a database connection and are not reported.

## Where to go next

- [Installation](/docs/installation): the `udb` command, the Rust crates, and how the TypeScript, Go and Rust clients get into a project.
- [Getting started](/docs/getting-started): a first schema, pushed and called from a client.
- [CLI reference](/docs/cli): every command and flag.
- [The language](/docs/language): datasources, models, access rules, functions.
- [PostgreSQL](/docs/postgresql) and [Redis](/docs/redis): what each backend does with a schema.
- [Clients](/docs/clients): the generated [TypeScript](/docs/clients/typescript) and [Go](/docs/clients/go) clients.
- [Studio](/docs/studio), [editors](/docs/editors) and [architecture](/docs/architecture).
