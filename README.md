# Unified DB

Experimental. One schema file (`.udb`) describes models, access rules and logic for the
databases an application uses; the `udb` command line checks it, pushes it to PostgreSQL,
generates typed clients, reports server statistics and opens a Studio on the data.

- **Backends:** PostgreSQL 17 or later ([specs/postgres.md](specs/postgres.md)) and Redis 7
  or later as a key-value store ([specs/redis.md](specs/redis.md)).
- **Language:** [specs/schema-language.md](specs/schema-language.md). Editor support (VS
  Code, Zed, tree-sitter) is in [editors/](editors/README.md).
- **Clients:** TypeScript, Go and Rust, generated into your project with their runtime.
  The Rust one, its tests and the measurement behind its drivers are in
  [clients/rust](clients/rust/README.md).
- **Example:** [examples/store](examples/store/README.md) uses two PostgreSQL servers and a
  Redis server from one schema.

## Build and check

Rust 1.93 or later.

```sh
cargo build -p udb          # the udb binary, in target/debug/udb
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Tests that need a server are skipped unless its variable is set: `UDB_PG_URL` (PostgreSQL
17+; each test makes and drops its own database), `UDB_PGVECTOR_URL`, `UDB_CITUS_URL`,
`UDB_REDIS_URL` (Redis 7+; the tests use its databases 5 to 13, which must be empty, and load
function libraries into the server), `UDB_PG_PROMOTE_URL` (a streaming standby of
`UDB_PG_URL` that one test promotes, so a throwaway pair; a superuser on it), `UDB_PG_REPLICA_URL` (a standby streaming from
`UDB_PG_URL`, which must then be a superuser on a throwaway primary: those tests change
server parameters and slots), and for logical replication `UDB_PG_SUBSCRIBER_URL` (a second
server) with `UDB_PG_PUBLISHER_FROM_SUBSCRIBER` (the address of `UDB_PG_URL` as that second
server reaches it; `UDB_PG_URL` must run with `wal_level = logical`). Tests that push a
redis datasource share the server's function libraries: run the Rust, TypeScript and Go
suites one after another against one Redis, not at once.

## Commands

```sh
udb validate schema.udb        # check offline
udb diff schema.udb            # the SQL push would run
udb push schema.udb            # make each PostgreSQL datasource match, one transaction each
udb migrate dev schema.udb     # or: write the change to migrations/ as SQL, and apply it
udb migrate deploy schema.udb  # apply the migration files a database has not seen
udb generate schema.udb        # the clients and diagrams its generator blocks name
udb explain schema.udb payOrder  # what a routine becomes: its call, its statements, the SQL or Lua
udb stats schema.udb           # what each datasource's server reports about itself
udb studio schema.udb          # browse, query and monitor every datasource in a browser
udb --help                     # every command; udb help push for one
```

The file can be left out: a command then uses `schema.udb` or `udb/schema.udb` of the
directory it runs in, and says which. Kept as `udb/schema.udb`, the schema has its migrations
beside it in `udb/migrations/`. With both files there, or neither, the command asks for a name.

```
udb push                       # the same, on udb/schema.udb
udb migrate dev --name add_orders
udb studio
```

Each datasource reads its connection URL from the variable its block names:

```
datasource store {
  provider "postgresql"
  version  "17"
  url      env("STORE_DATABASE_URL")
}
```

A wrong command line exits 2 and names the nearest command; a command that ran and failed
exits 1. `udb completions zsh|bash|fish` prints a completion script.

## Statistics

`udb stats FILE [--datasource NAME] [--json]` only reads. For PostgreSQL: connections,
transactions, cache hit ratio, row counts, sizes, replicas, per-table figures and, when the
`pg_stat_statements` extension is installed, the slowest statements. For Redis: memory,
clients, command rate, key hit ratio, keys and CPU time from `INFO`.

These are the server's own counters. The host's CPU, memory and disk are not visible to a
database connection and are not reported.

## Studio

`udb studio FILE [--port PORT] [--open]` starts a local web interface ([studio/](studio/README.md),
needs [Bun](https://bun.sh)) on every datasource of the schema:

- tables and rows of a PostgreSQL datasource; the hashes of each model of a Redis one;
- a console: SQL for PostgreSQL, one command at a time for Redis;
- live statistics, the same readings as `udb stats`, every two seconds;
- an entity diagram of a PostgreSQL datasource.

It serves `127.0.0.1` only and has no sign-in. An API call must name the Studio's own host and origin, so a page of another site cannot use it; another program or user on the same machine can, with the database access the Studio holds, for as long as it runs. Stop it when done, and do not run it on a shared machine. The browser opens only with `--open`. Connection URLs stay in
the `udb` process. A record is inserted, edited or deleted one at a time by its primary
key; anything wider goes through the console, as written, and is not undone. A graph view
follows foreign keys between records and shows the statements it read.

## Install and release

Prebuilt `udb` binaries for macOS, Linux and Windows are attached to GitHub releases, with an
install script that fetches them; an npm launcher is prepared for later; `./install.sh`
builds from this checkout instead. The
[installation page](https://unified-orm.knoxpo.com/docs/installation) has each way.
[docs/releasing.md](docs/releasing.md) says how a release is built, checked and published, and
why the crates are not on crates.io yet.

## Documentation site

[apps/docs](apps/docs) is the documentation site: Markdown pages in `apps/docs/content/docs`,
rendered at build time and shown with Fumadocs UI. It needs [Bun](https://bun.sh). The logo is
in [assets/](assets).

```sh
cd apps/docs
bun install
bun run dev      # render the pages, then serve them with reload on change
bun run check    # render, type-check, build to dist/ with one HTML entry per route
```

A link to a page or heading that does not exist, or a page no `meta.json` lists, stops the
build.

## Limits

- Experimental: formats, commands and generated code may change without migration. What
  would lift that, decided 2026-12-18: an existing Prisma application (Knoxpo Planner) moved
  over on a branch of its own repository, with its endpoints on the generated clients, and
  every check above green. So far its database, made by 32 Prisma migrations, is read by
  `udb pull` (one table left out: an unbounded `numeric` column) and taken over by
  `udb adopt` with nothing left to plan; the application itself is not moved yet.
- Moving from Prisma: `udb import prisma`, `udb pull` and `udb adopt` (see
  [postgres.md](specs/postgres.md), Adopting a database and Moving from Prisma).
- Not built: a hosted Studio, row editing in the Studio, host-level metrics.
- No continuous integration has run on a hosted runner for this layout yet; the checks
  above are the ones to run locally.
- The database engine this repository once held is kept at the git tag `engine-final`.

## Licence

Copyright (c) 2026 Knoxpo. Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
