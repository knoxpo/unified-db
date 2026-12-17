# Architecture and lifecycle

One schema file is parsed into one schema model, and everything else reads that model: the checks, the push to PostgreSQL and Redis, the migration files, the generated clients, the diagrams, the language server and the Studio. This page follows a schema through that path and says where each part lives in the code.

Unified DB is experimental. What is described here is what the code does today; formats, commands and generated code may change.

## The lifecycle

::figure lifecycle

1. **Text.** A `.udb` file, at most 1 MiB, with the files it imports. `udb` reads it from the path you name, or from `schema.udb` or `udb/schema.udb` of the directory it runs in.
2. **Parse and check.** `parse.rs` turns the text into a `Schema` (`ir.rs`, `model.rs`), with routines parsed and checked by `logic.rs`. Parsing ends in `Schema::validate`, which also runs the capability check of `caps.rs`: every model and routine may ask only for what its datasource's engine supports. An error carries a line and a column. There is no second, looser reading: `udb validate`, the language server's diagnostics and every command go through this one function.
3. **Split by datasource.** `Schema::narrow(name)` gives one datasource's part of the schema: the models placed in it and what they use. A command works on one part at a time.
4. **Apply.** Either `udb push` (compare with the live server and make it match) or `udb migrate` (write the change as SQL files and apply them; PostgreSQL only). `udb diff` prints what a push would run and changes nothing.
5. **Generate.** `udb generate` writes what the file's `generator` blocks name: TypeScript, Go and Rust clients, Mermaid and draw.io diagrams. A generated TypeScript client embeds the schema model it was generated from, with a model version (`MODEL_VERSION`, currently 1) that a runtime refuses to read if it is not its own.

`udb studio` reads the schema file at start to know the datasources and their models ([Studio](/docs/studio)). The same model also serves, without a database:

- `udb lsp`, the language server ([Editor support](/docs/editors));
- `udb diagram` ([Diagrams](/docs/diagrams));
- `udb explain`, which shows what a routine becomes;
- the Studio's "Schema file" diagrams.

For PostgreSQL the apply step works on a second, lower shape. `udb::desired` lowers a part of the schema to a `State` (schemas, enum types, tables, functions, roles and policies); `introspect::state` reads the live database into the same `State`; `diff::plan` turns the difference into a list of SQL statements, with what would lose data listed apart. Redis has no catalog to introspect, so a push compares the schema with what the last push recorded in the hash `udb:meta`.

::figure dataflow

## Crate layout

Two crates in one Cargo workspace, Rust 1.93 or later, `unsafe` forbidden. `udb-schema` makes no connection; `udb` holds everything that talks to a server.

### `crates/udb-schema`

The language, the schema model, and what is generated from it without a database.

| File | What it is for |
| --- | --- |
| `lib.rs` | The crate's public surface: `parse`, `parse_at`, `parse_file`, `print`, `format`, the model types. |
| `parse.rs` | Schema text to a validated `Schema`, with imports and the built-in plugin `udb:crypto`. |
| `ir.rs` | The schema model: `Schema`, `Model`, `Datasource`, `Provider`, `Generator`, and `Schema::validate`. |
| `model.rs` | Values and settings the model carries. Their JSON forms are part of what a generated client embeds. |
| `logic.rs` | Routines (functions, procedures, triggers, actions): parsed and checked in one pass into a tree a backend compiles. |
| `batch.rs` | `batch(…)`: what its body lowers to, and the proof that running it set-based gives what row by row gives, or the refusal. |
| `caps.rs` | What each kind of datasource supports (`Caps`), and the check that models and routines ask for nothing else. |
| `dialect.rs` | The `Dialect` trait and its two implementations (below). |
| `redis.rs` | What a redis model may hold beyond a row per key, and which key, unique value or index answers a query. |
| `cluster.rs` | The `cluster { … }` block of a postgresql datasource: parsing and the checks that need no server. |
| `deps.rs` | What a declaration needs from its file, so an import brings it along. |
| `print.rs` | Canonical schema text: `parse(print(schema)) == schema`. |
| `generate.rs` | The TypeScript client generator. |
| `owned.rs` | Runtime and adapter files a generator writes once and then leaves to you, with the hash that tells an edited file from an untouched one. |
| `diagram.rs` | Mermaid and draw.io diagrams of a schema. |
| `lsp.rs`, `lsp/logic.rs`, `lsp/navigate.rs` | The formatter and the language server. |
| `plugins/crypto.udb` | The built-in plugin a schema imports as `"udb:crypto"`. |
| `tests.rs`, `lsp/tests.rs` | Tests; none needs a server. |

### `crates/udb`

The `udb` binary and the library behind it.

| File | What it is for |
| --- | --- |
| `main.rs` | The command line: one table of commands, argument handling, and each command's steps. |
| `cli.rs` | Help pages, the nearest-command hint and shell completions, all from that one table. |
| `lib.rs` | `State` and the lowering of a schema to it (`desired`, `desired_for`, `parts`); `ident`, `literal` and `printable`; the names of udb's own tables. |
| `backend.rs` | The `Backend` trait and its two implementations (below). |
| `push.rs` | A push as each engine makes it, and the steps `partitions`, `migrate deploy` and `cluster check` share with it. |
| `introspect.rs` | Connects to PostgreSQL (TLS when the server offers it), reads its version and a live database into a `State`, applies a plan. |
| `diff.rs` | Plans the SQL that takes a live `State` to the desired one. |
| `migrate.rs` | Migration files: `dev`, `deploy`, `status`, `resolve`, `reset`. |
| `access.rs` | Roles, grants and row-level security from `role`, `@@allow`, `policy` and `@deny`. |
| `logic.rs` | Compiles routines to PL/pgSQL. |
| `cluster.rs` | Reads a PostgreSQL server's replication, compares it with the `cluster` block, and gives the statements that close the difference. |
| `outbox.rs` | The redis writes of actions, queued in PostgreSQL and made after the commit. |
| `redis.rs` | A small blocking Redis client (RESP2 over TCP or TLS, bounded replies) for `udb` itself. |
| `redis_push.rs` | `udb push` for a redis datasource: the server check, the plan, the steps, the record. |
| `redis_fn.rs`, `redis_fn.lua` | The function library a redis push loads: Rust lays out the models and compiles the routines, the Lua file is what they run on. |
| `go.rs`, `runtime.go` | The Go client generator for PostgreSQL, and its runtime. |
| `go_redis.rs`, `runtime_kv.go` | The Go client generator for a redis datasource, and its runtime. |
| `rust.rs`, `runtime.rs`, `runtime_kv.rs` | The Rust client generator, for both kinds of datasource, and its two runtimes. The runtimes are not modules of this crate: they are text it writes into a generated crate, compiled and tested in `clients/rust`. |
| `explain.rs` | `udb explain`. |
| `advise.rs` | `udb advise`. |
| `stats.rs` | What a server reports about itself, for `udb stats` and the Studio. |
| `studio.rs` | The Studio's database side and the launcher of its web interface. |
| `tests/` | Integration tests against real servers (see Testing). |

### Beside the crates

| Directory | What it holds |
| --- | --- |
| `clients/typescript` | The TypeScript runtime (`runtime/`) and adapters (`adapters/`) that `udb generate` copies into a project, and their tests. `owned.rs` embeds these files at build time. |
| `clients/go` | Checked-in generated Go clients and their tests, by subject: `action/`, `cache/`, `relations/`, `routed/`. |
| `studio/` | The Studio's web interface: a Bun server (`server.ts`, `bridge.ts`) and a React page (`src/`). No database code. |
| `editors/` | The VS Code extension, the Zed extension, the tree-sitter grammar and the file icon. |
| `examples/store` | One schema over two PostgreSQL servers and a Redis server, with a TypeScript and a Go program and generated diagrams. |
| `fuzz/` | One cargo-fuzz target for the schema language, in its own workspace. Its README says no coverage-guided campaign has run on it yet. |
| `specs/` | The written specifications: `schema-language.md`, `postgres.md`, `redis.md`. |
| `install.sh` | Installs `udb` from the checkout into `~/.cargo/bin`; with `--editors`, the two editor extensions as well. |

## Dialect and Backend

An engine answers through two interfaces. `Dialect` is the pure half: what the schema language may ask of the engine. `Backend` is the live half: what a command needs of a server. They are split because `udb-schema` must stay free of connections; the parser, the language server and the generators all read `Dialect`.

### `Dialect`

From `crates/udb-schema/src/dialect.rs`, comments shortened:

```rust
pub trait Dialect: Sync {
    fn provider(&self) -> Provider;
    /// What a datasource of this engine supports.
    fn caps(&self) -> Caps;
    /// The oldest major version the schema may name, an example of `version`,
    /// and what the server is called in a refusal.
    fn versions(&self) -> (u32, &'static str, &'static str);
    /// What `model` uses, within the capabilities, that the engine cannot hold exactly.
    fn check_model(&self, schema: &Schema, source: &str, model: &Model) -> Result<(), String>;
    /// What a function or procedure over this engine's models may not do.
    fn check_routine(
        &self,
        schema: &Schema,
        source: &str,
        routine: &Routine,
        all: &[&Routine],
    ) -> Result<(), String>;
}

pub fn of(provider: Provider) -> &'static dyn Dialect {
    match provider {
        Provider::Postgresql => &Postgresql,
        Provider::Redis => &Redis,
    }
}
```

| Method | PostgreSQL answers | Redis answers |
| --- | --- | --- |
| `provider` | `Provider::Postgresql` | `Provider::Redis` |
| `caps` | the `POSTGRESQL` table of `caps.rs` | the `REDIS` table |
| `versions` | `(17, "17, 19", "PostgreSQL")` | `(7, "7, 8", "Redis")` |
| `check_model` | always `Ok`: the database checks a model when it is pushed | `redis::check_model` |
| `check_routine` | always `Ok`, for the same reason | `redis::check_routine` |

A method is in the trait only when every engine has an answer of its own for it. What one engine alone has (partitions, tenants, the `cluster` block, the function library) stays in that engine's modules, behind a capability the others refuse by name.

### `Backend`

From `crates/udb/src/backend.rs`, comments shortened:

```rust
pub trait Backend {
    /// Refuses a server the datasource of `part` cannot be applied to.
    fn check(&mut self, part: &Schema) -> Result<()>;
    /// What the server reports about itself, with what `part` declares of it.
    fn stats(&mut self, part: &Schema) -> Result<Sample>;
    /// Prints what a push of `part` would run. Changes nothing.
    fn diff(&mut self, part: &Schema, options: &Options) -> push::Result<()>;
    /// Makes the server match `part` and records it. Gives what is owed once
    /// every datasource of the schema is pushed, for `settle`.
    fn push(&mut self, part: &Schema, options: &Options) -> push::Result<Option<Vec<String>>>;
    /// What a push left for the end, once every datasource's own push is made.
    fn settle(&mut self, part: &Schema, options: &Options, owed: &[String]) -> push::Result<()>;
}

pub fn connect(provider: Provider, url: &str) -> Result<Box<dyn Backend>> {
    Ok(match provider {
        Provider::Postgresql => Box::new(Postgres::connect(url)?),
        Provider::Redis => Box::new(Redis::connect(url)?),
    })
}
```

| Method | `Postgres` | `Redis` |
| --- | --- | --- |
| connecting | reads `server_version_num` and refuses a server older than 17 | opens the connection |
| `check` | refuses a major version the datasource's `version` does not list | reads `INFO`: refuses a major version not listed, a server older than 7, a Redis Cluster, and rows recorded in another format |
| `stats` | the server's counters, with the cluster reading when the datasource has a `cluster` block | the fields of `INFO` |
| `diff` | prints the cluster's steps, then the SQL for the shared tables and each tenant | prints the steps a push would take |
| `push` | the cluster's steps outside a transaction, then one transaction; returns the subscriptions still to create | runs the steps and writes the record last; returns nothing owed |
| `settle` | creates or refreshes subscriptions, once every datasource's tables and publications exist | nothing to do |

`Options` carries the schema text to record, `--prune`, `--accept-data-loss`, `--no-cluster` and the tenant scope. A redis datasource has no tenants and no `cluster` block, so its backend does not read those two.

### How push and diff use them

`udb push` and `udb diff` open each datasource's server and ask it, whatever its engine. In `main.rs` one closure does it for both commands:

```rust
let open = |part: &udb_schema::Schema| -> Result<Box<dyn udb::backend::Backend>> {
    let provider = (part.datasource()).map_or(udb_schema::Provider::Postgresql, |d| d.provider);
    let mut server = udb::backend::connect(provider, &url_for(Some(part))?)?;
    server.check(part)?;
    Ok(server)
};
```

A schema without a `datasource` block is treated as one PostgreSQL database. The order of a push:

1. Each postgresql datasource, with those that subscribe to another's publication first, so their mirror tables exist before rows arrive: `open(part)?.push(…)`.
2. `settle` for each datasource whose push left subscriptions owed.
3. Each redis datasource: `open(part)?.push(…)`.

Each datasource is its own connection and its own record. A later one failing leaves the earlier ones applied.

Not everything goes through `Backend`. `partitions`, `migrate`, `cluster check`, `advise`, `tenants`, `outbox` and `info` are PostgreSQL's own commands and connect to it directly; `stats` uses `Backend::stats`; the Studio keeps its own connections. The client generators branch on the provider rather than going through `Dialect`.

## Engine choice by provider and version

A datasource names its engine and, optionally, the server versions the schema is for:

```udb
datasource store {
  provider "postgresql"
  version  "17, 19"
  url      env("STORE_DATABASE_URL")
}
```

`provider` is parsed once into the `Provider` enum, and `dialect::of(provider)` gives the engine's `Dialect`. From then on nothing compares provider names as text.

**When the schema is read** (no connection):

- A datasource without `provider` is refused: `` a datasource needs `provider "postgresql"` ``.
- An unknown provider is refused at its position: `` provider `mysql`: use "postgresql" or "redis" ``.
- `version` is a comma-separated list of major versions. Each must be a number at or above the dialect's floor, or the file is refused: `` version `16`: list PostgreSQL major versions, 17 or later, such as "17, 19" ``; for Redis, `` version `6`: list Redis major versions, 7 or later, such as "7, 8" ``. No upper bound is checked. Without `version`, any supported server is accepted.
- A `cluster` block, `outbox` or `rules` on a datasource whose capabilities lack it is refused at that setting.
- Every model is checked against its datasource's `Caps`. The first thing it uses that the engine lacks is named as the schema writes it:

```text
g.udb:4:7: model `A`: @@ttl is not supported on datasource `db` (postgresql)
```

What the two capability tables say:

| Capability | PostgreSQL | Redis |
| --- | --- | --- |
| Relations | yes | yes, narrowed by the dialect: a relation references a primary key and needs an index on its fields |
| `@edge` and traversals | yes | no (refused by the dialect) |
| `@unique`, `@@index`, `@was` and `@@was`, a primary key of several fields | yes | yes |
| `@@jsonIndex`, `@@vectorIndex` | yes | no (refused by the dialect) |
| `@default` | yes | yes, except a default that calls a function of the schema |
| Functions and procedures | yes | yes |
| Triggers | yes | no (refused by the dialect) |
| `@@search` | yes | no |
| `@@partition`, `@@tenant`, `@@shard` | yes | no |
| `@@allow`, `policy`, `@deny` | yes | no |
| `@@check` | yes | no |
| `@@namespace`, `@@storage(MemoryOnly)` | yes | no |
| `Vector` and `File` columns, columns of a declared `type` | yes | no |
| A `cluster` block | yes | no |
| Actions run in it | yes | no (an action can only queue writes for it) |
| `@@ttl`, `@@paging`, `chunk`, `outbox` | no | yes |

The capability table is the coarse gate, and the rows marked "refused by the dialect" are where the table says yes and Redis's `check_model` or `check_routine` then says no: they refuse what the function library cannot hold exactly. PostgreSQL's two checks accept everything and leave the rest to the database at push time. The page on [Redis](/docs/redis) lists what a redis model takes. Relations, edges, rule conditions and routines must stay inside one datasource, since no statement or transaction spans two databases.

**When a server is connected to:**

- PostgreSQL: connecting reads `server_version_num` and refuses anything older than 17 (`PostgreSQL 17 or later is required; the server is 16`). `check` then compares the major version with the datasource's list: `` the server is PostgreSQL 18; the schema's datasource `db` is for version 17, 19 only ``. The server's version is not used to change the SQL that is planned. One server capability is read besides the version: whether the `vector` extension can be created.
- Redis: `check` reads `INFO` and applies the version list and the floor of 7 the same way, refuses a server with `cluster_enabled:1`, and refuses rows recorded in a format other than this `udb`'s. A server without Redis Functions is refused when a push or a diff asks which library it holds.

`udb info` connects to a PostgreSQL URL (`--url`, else `DATABASE_URL`) and prints two lines: the server's version and `vector extension available: true|false`. It does not read a schema file and has no Redis form.

Which commands apply the version list: `push`, `diff`, `partitions`, `migrate`, `advise` (when it connects), `cluster check`, `outbox`, `stats` for a postgresql datasource, and the Studio's PostgreSQL connections. `stats` and the Studio read a Redis server whatever its version.

## Invariants

The rules in `AGENTS.md`, and where the code keeps them.

**One model for every backend.** There is one parser and one `Schema`. Backends, generators, the language server, diagrams and the Studio take a `Schema`; none reads the text again. The capability table is one table, so the parser, the language server and each backend refuse the same thing in the same words.

**Reject rather than approximate.** A construct an engine cannot honour exactly is an error at the schema position: the capability check, the dialect's model and routine checks, and refusals such as `chunk` outside a redis model or a `batch` body that cannot be proved independent. The migration commands refuse `@@tenant`, range-partitioned and `@@shard` models and point to `push` instead.

**One transaction per datasource push, recorded.** `push::commit` opens one transaction, plans and applies the shared tables and then each tenant in turn, runs the cluster's transactional statements, inserts one row into `public._udb_migrations` holding the SQL applied and the schema text, and commits. With nothing to do it prints `already up to date` and records nothing.

**What cannot run in a transaction runs before it.** For a `cluster` block, `push::cluster_steps` first reads the server and refuses the push before any change when the server differs in a way udb may not change. Then each `ALTER SYSTEM`, the reload and each slot statement runs on its own and is recorded in the ledger on its own. A value already written and waiting for a restart is not written again. Subscriptions are made after every datasource's transaction, each recorded on its own, as the variable's name and not the address. `--no-cluster` skips all of it. udb never restarts a server; it reports which parameters wait for one.

**A push to Redis is steps throughout.** Load the function library, rename keys, rename fields, rebuild unique values and indexes, remove keys. Each is safe to run again. The record (`udb:meta`: format and models) and a history entry (`udb:history`) are written last, in one `MULTI`, so a push that stops early leaves the old record and the next push plans the same steps. While it rebuilds, `udb:meta` holds `building`, and an interrupted rebuild is taken up again by the next push.

**A migration file runs in one transaction with its history row.** `migrate.rs` runs a file's statements and inserts its name and checksum into `public._udb_migration_history` in the same transaction; a file that fails leaves neither. `migrate dev` plans the new file in a shadow database made on the same server and dropped afterwards.

**Data loss needs a flag.** A PostgreSQL plan lists what it would lose apart from its statements, and a push with such a list stops unless `--accept-data-loss` is given. Dropping what the schema no longer has needs `--prune` as well. On Redis, a model's keys are removed only with `--prune`, and that removal needs `--accept-data-loss`. `migrate reset` requires the flag.

**Statements are sent one at a time.** `introspect::apply` sends each planned statement through the extended protocol, which refuses a string holding more than one command, so text from a schema file (a `@@check` expression) cannot carry a second statement. Migration files are split and sent a statement at a time. Names go through `ident` and text values through `literal`.

**URLs come from the environment and are not written out.** A datasource's `url` takes only `env("NAME")`; a literal URL does not parse. The commands also accept `--url`. Generated clients carry no URL. The Studio's session sends the browser the variable's name and whether it is set, never its value. Where a server's own error could repeat an address (creating a subscription), the message is withheld and only the SQLSTATE is shown; an unreachable standby is reported by its variable's name.

**Text a server supplies is data.** Identifiers from the catalog are quoted before they enter a statement. `printable` escapes control characters before server text reaches a terminal. Redis replies are bounded by the client, and the Studio cuts a value at 4,096 characters. A key prefix read back from `udb:meta` must be a plain ASCII identifier other than `udb` before it may become a `SCAN` pattern.

## Adding a backend

The traits show the shape of the work, and nothing more is promised here: no third engine exists, and the traits were extracted from the two that do.

1. A variant of `Provider` in `ir.rs`, with its name in `as_str`.
2. A `Dialect`: a `Caps` table, the version floor, `check_model` and `check_routine`; and an arm in `dialect::of`.
3. A `Backend`: connecting, `check`, `stats`, `diff`, `push`, `settle`; and an arm in `backend::connect`.

Both `of` and `connect` match on every variant without a wildcard, so the compiler lists what is missing. It also lists the other places that match on `Provider`.

What the traits do not cover, and a new engine would still need: client generation (the generators branch on the provider), the Studio's browsing and console (written for PostgreSQL and Redis), `udb explain`, and a decision for each PostgreSQL-only command.

## Testing

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo test --workspace` always runs the unit tests of both crates and `crates/udb/tests/cli.rs` (help, version, completions, usage errors). The other files in `crates/udb/tests/` need a server and skip, printing a notice, when their variable is unset. A skipped test is not a passed check.

| Test file | Needs | Notes |
| --- | --- | --- |
| `pg.rs` | `UDB_PG_URL` | PostgreSQL 17+. Each test makes and drops its own database. Vector tests need `UDB_PGVECTOR_URL`; the sharding test needs `UDB_CITUS_URL`. |
| `access.rs`, `migrate.rs` | `UDB_PG_URL` | The user must be able to create databases and roles. |
| `redis.rs` | `UDB_REDIS_URL` | Redis 7+. Uses databases 11, 12 and 13, which must be empty, and loads function libraries. |
| `backend.rs` | `UDB_PG_URL`, `UDB_REDIS_URL` | Both engines behind `dyn Backend`. Uses Redis database 4. |
| `outbox.rs` | `UDB_PG_URL`, `UDB_REDIS_URL` | Uses Redis databases 5, 6 and 8. One test also needs `UDB_PG_PROMOTE_URL`, a streaming standby that it promotes: a throwaway pair. |
| `studio.rs` | `UDB_PG_URL`, `UDB_REDIS_URL` | The Studio's session; changes only tables and keys of its own. |
| `cluster.rs` | `UDB_PG_URL`, `UDB_PG_REPLICA_URL` | A superuser on a throwaway primary and its standby. Changes server parameters and slots and puts them back. |
| `subscription.rs` | `UDB_PG_URL`, `UDB_PG_SUBSCRIBER_URL`, `UDB_PG_PUBLISHER_FROM_SUBSCRIBER` | Logical replication between two servers; the publisher runs with `wal_level = logical`. |

The client suites have their own runners and use the same variables: `clients/typescript` (`npm test`, `npm run check`; Redis databases 9 and 10) and `clients/go` (`go test`; Redis database 7, and `UDB_PG_RELATIONS_URL` for the relations test). They find the built binary at `target/debug/udb` or through `UDB_BIN`. The Studio has `bun run check` and `bun test`, which use a stand-in database process.

Tests that push a redis datasource share the server's function libraries, so run the Rust, TypeScript and Go suites one after another against one Redis, not at once.

No continuous integration has run on a hosted runner for this layout; these are checks to run locally.
