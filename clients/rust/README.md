# Rust clients and their tests

The crates here are what `udb generate` writes for this repository's test schemas, checked
in so their tests run against them, as `clients/go` holds the Go ones. They are a workspace
of their own, not part of the repository's.

| Crate | Schema | What its tests hold |
| --- | --- | --- |
| `blog` | `clients/go/blog.udb` | tables, conditions, cursor and offset paging, batches, roles, search, vectors, graph walks, transactions, prepared statement reuse, rollback of a dropped transaction |
| `relations` | `clients/go/relations/relations.udb` | `load_…` and `where_…` over a self relation and a key of two columns |
| `shop` | `clients/typescript/test/action/shop.udb` | one crate over a PostgreSQL and a Redis datasource: actions, the outbox, `drain` |
| `cache` | `clients/typescript/test/kv/cache.udb` | the Redis client: rows, unique values, indexes, paging, expiry, routines |
| `routed` | `clients/go/routed/routed.udb` | read routing against a primary and a streaming standby; cluster status |
| `guarded` | `clients/rust/guarded/guarded.udb` | two datasources: `rules "client"`, where `run_as` alone applies a role's rules to every statement, and `rules "both"`, where PostgreSQL enforces them too; `Numeric`, `Lists`, and keys of a Float, an Interval and five fields |
| `sharded` | `clients/rust/sharded/sharded.udb` | on Citus: `shard`, a client limited to one shard key; and `rules "client"` on distributed tables |
| `testkit` | | what the tests share: a database of their own, and `udb push` |
| `driver-bench` | | the measurement behind the driver choice, in [DRIVERS.md](DRIVERS.md) |

In each client crate `src/lib.rs` and the datasource modules are generated; `src/runtime.rs`
and `src/runtime_kv.rs` are the runtime as written (`crates/udb/src/runtime.rs`,
`runtime_kv.rs`); `Cargo.toml` is the generated manifest with the tests' dependencies added.
A test of `crates/udb` fails when any of them is stale, and names the command to regenerate.

## Running

Build `udb` first (`cargo build -p udb` at the repository root): the tests push their schema
with it. Each test needs a server named by a variable and is skipped, saying so, without it.

| Variable | Server | Used by |
| --- | --- | --- |
| `UDB_PGVECTOR_URL` | PostgreSQL 17 or later with pgvector | `blog` |
| `UDB_PG_URL` | PostgreSQL 17 or later, as a superuser | `relations`, `shop`, `routed`, `guarded` |
| `UDB_CITUS_URL` | PostgreSQL with Citus, as a superuser | `sharded` |
| `UDB_CITUS_CLUSTER_URL` | a database of a Citus coordinator with worker nodes added, nothing pushed to it | `sharded`, its test on worker nodes. Once it has run, the same database serves the Go and TypeScript tests as `UDB_CITUS_SHARDED_URL` |
| `UDB_PG_REPLICA_URL` | a streaming standby of `UDB_PG_URL` | `routed` |
| `UDB_REDIS_URL` | Redis 7 or later; its databases 7 and 8 must be empty | `cache`, `shop` |

```sh
cargo test --manifest-path clients/rust/Cargo.toml
```

Each PostgreSQL test makes its own database, `udb_rs_<name>`, dropping an earlier one of
that name. The Redis tests push the datasource `cache`, as the TypeScript and Go ones do: a
server holds one library of that name, so run the three suites one after another.
