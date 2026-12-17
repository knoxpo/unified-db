# The Rust client's drivers

The generated Rust client runs on **tokio-postgres with a deadpool-postgres pool** for
PostgreSQL and on **redis-rs with one multiplexed connection** for Redis. Both were picked
from the measurement below, not from habit. `driver-bench/` is the program; run it again
when a driver has a major release.

```sh
UDB_PG_URL=postgres://… UDB_REDIS_URL=redis://… cargo run --release -p driver-bench
```

## What was measured

2026-12-17, on an Apple M5 Max (18 cores) against `pgvector/pgvector:pg19` and `redis:8` in
Docker 29.9 on the same machine, release builds, Rust 1.93.1. tokio-postgres 0.7.19 with
deadpool-postgres 0.15.0, sqlx 0.8.6, redis-rs 1.8.5, fred 10.1.0. One table of 10,000 rows
with seven columns (two `bigint`, three `text`, one nullable, a `timestamptz`); every row is
decoded into a struct. Pools of 16 connections. Each case runs twice and the second run is
reported, so connections are open and statements prepared. Throughput is the whole run;
latencies are per operation.

sqlx pings a connection each time it leaves the pool unless told not to. deadpool's fast
recycling does not, so `test_before_acquire(false)` is set for sqlx; with the ping left on
sqlx is about half as fast again.

### PostgreSQL

| operation | driver | tasks | ops/s | p50 µs | p99 µs |
| --- | --- | --- | --- | --- | --- |
| point read | tokio-postgres + deadpool | 1 | 6449 | 152 | 225 |
| point read | sqlx | 1 | 5313 | 175 | 316 |
| point read | tokio-postgres + deadpool | 32 | 35045 | 877 | 1600 |
| point read | sqlx | 32 | 19302 | 1619 | 3069 |
| 100-row read | tokio-postgres + deadpool | 1 | 4418 | 216 | 534 |
| 100-row read | sqlx | 1 | 3682 | 256 | 583 |
| 100-row read | tokio-postgres + deadpool | 32 | 15646 | 1836 | 4874 |
| 100-row read | sqlx | 32 | 10785 | 2824 | 5427 |
| update returning | tokio-postgres + deadpool | 1 | 3883 | 246 | 431 |
| update returning | sqlx | 1 | 3660 | 263 | 408 |
| update returning | tokio-postgres + deadpool | 32 | 20411 | 1449 | 2517 |
| update returning | sqlx | 32 | 13101 | 2381 | 4200 |

tokio-postgres is ahead in every case: 6% to 21% with one task, 45% to 82% with 32.

### Redis

One `FCALL` of a function that returns a hash, which is the shape of every call the client
makes.

| operation | driver | tasks | ops/s | p50 µs | p99 µs |
| --- | --- | --- | --- | --- | --- |
| FCALL | redis-rs, multiplexed | 1 | 6271 | 152 | 299 |
| FCALL | fred, one connection | 1 | 6455 | 152 | 224 |
| FCALL | fred, pool of 4 | 1 | 6066 | 155 | 342 |
| FCALL | redis-rs, multiplexed | 64 | 153381 | 390 | 754 |
| FCALL | fred, one connection | 64 | 147909 | 413 | 756 |
| FCALL | fred, pool of 4 | 64 | 131637 | 471 | 832 |

The two are within 4% of each other, which run-to-run variation covers. A pool of
connections is slower than one multiplexed connection here: every call is one short
command, and one socket batches them better than four.

## The choice

**PostgreSQL: tokio-postgres + deadpool-postgres.**

- It is faster in every case measured, and by the most where a server has many requests in
  flight.
- sqlx's distinguishing feature is its compile-time checked query macros. They need a
  database, or a saved query cache, when the program is built. `udb generate` already writes
  typed code from the schema, so the macros would check nothing the generator does not
  know, and the client would use only sqlx's runtime API: the slower half, without the
  reason to choose it. It is also the larger dependency: 124 crates under sqlx as built
  here, 75 under tokio-postgres.
- Values travel in PostgreSQL's binary format, typed by the server's own parameter types:
  an `i64` passed where the column is `integer` is an error, not a silent cast.
- `prepare_cached` of deadpool-postgres keeps one prepared statement per connection and
  statement text. The runtime sends every statement through it, and writes statements so
  that their text does not vary with their values (`= ANY($1)` for a list, `LIMIT $n`).
- tokio-postgres pipelines: statements sent on one connection without waiting for each
  other's replies go out together. `create_many` uses that for its batch.

**Redis: redis-rs, `MultiplexedConnection`.**

- Speed does not separate the two, so the smaller dependency wins: as built for this
  measurement, `cargo tree` counts 68 crates under redis-rs (feature `tokio-comp`) and 86
  under fred.
- A `MultiplexedConnection` is one socket shared by every clone, and calls from many tasks
  are pipelined on it. That is what a client whose every call is one `FCALL` needs; there
  is no blocking command or transaction that would want a connection of its own.
- The runtime names the connection type once (`runtime_kv::Conn`). The file is the
  project's own, so a program that wants reconnection changes that alias to
  `redis::aio::ConnectionManager`, which is used the same way.

## What was not measured

- TLS, a server on another machine, or a pool smaller than the number of tasks waiting on a
  slow query: the pool's fairness under contention was not compared.
- Memory. Allocation counts were not taken; the runtime's design avoids the ones it can
  (a fixed statement and borrowed arguments for `find_one` and routine calls, rows decoded
  as they arrive rather than collected first).
- `COPY`, large objects, `LISTEN`: the client uses none of them.
