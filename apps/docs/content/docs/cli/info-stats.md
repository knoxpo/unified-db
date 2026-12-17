# info and stats

`udb info` prints a PostgreSQL server's version and whether the `vector` extension is available. `udb stats` prints what each datasource's server reports about itself. Both only read.

## udb info

Show the server version and optional capabilities.

### Synopsis

```sh
udb info [--url URL]
```

### Description

Connects to one PostgreSQL server and prints two lines:

- the version, from the server's `server_version_num`;
- `vector extension available`: whether the server has the pgvector extension to install (`pg_available_extensions`), which a schema with a `Vector` field needs. It does not say whether the extension is installed in this database; a push installs it when the schema asks for it.

It takes no schema file. The URL is `--url`, else `DATABASE_URL`. A datasource's `url env("NAME")` is not read, since no schema is.

`info` is for PostgreSQL only. For a Redis server, `udb stats` prints the version.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--url` | `URL` | `DATABASE_URL` | The connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The lines were printed. |
| `1` | There is no URL, the server cannot be reached, or it is older than PostgreSQL 17. |
| `2` | Usage error. |

### Examples

On the PostgreSQL 19 server with pgvector that `examples/store` uses:

```sh
udb info --url "$STORE_DATABASE_URL"
```

```text
PostgreSQL 19.0
vector extension available: true
```

With neither `--url` nor `DATABASE_URL` (exit 1):

```text
no --url or DATABASE_URL
```

### See also

- [`udb stats`](#udb-stats)
- [Connection URLs](/docs/cli#connection-urls)

## udb stats

Show what each datasource's server reports about itself.

### Synopsis

```sh
udb stats [FILE] [--json] [--datasource NAME] [--url URL]
```

### Description

Connects to every datasource of the schema, PostgreSQL and Redis, and prints one reading of each server's own counters. Nothing is written. A schema with no `datasource` block is read as one PostgreSQL database named `default`.

**PostgreSQL.**

| Line | What it is |
| --- | --- |
| `server`, `uptime` | Version and time since start. |
| `database` | The database's name and size. |
| `connections` | Connections in use of `max_connections`, by state. |
| `longest query` | The longest running statement, when one is running. |
| `transactions` | Committed and rolled back. |
| `cache hit ratio` | Buffer hits over buffer reads. |
| `rows` | Inserted, updated, deleted, fetched. |
| `deadlocks`, `temp files` | Deadlocks counted; bytes written to temporary files. |
| `replica` | Each connected replica: its name, state and lag. |
| cluster lines | For a datasource with a `cluster` block: the same reading as [`udb cluster check`](/docs/cli/cluster), with its `DRIFT` marks. |
| `table` | The ten largest tables: the planner's row estimate (`?` before the table was ever analyzed) and size. `--json` lists all. |
| `statement` | With the `pg_stat_statements` extension installed: the five statements that took the most total time, with their calls. `--json` holds ten. |

`udb`'s own tables (`_udb_migrations` and the like) are listed like any other.

**Redis.** From the server's `INFO`: version and role, uptime, memory used, peak and limit, connected and blocked clients, commands per second and in all, the key hit ratio, the number of keys per database, expired and evicted keys, and CPU seconds.

**Checks.** A PostgreSQL server older than 17 is refused, as is one of a major version the datasource's `version` does not list. A Redis server's version is not checked against the datasource by `stats`.

**JSON.** `--json` prints one array, an object per datasource, `{"datasource": NAME, "stats": {...}}`. `stats.provider` is `postgresql` or `redis` and decides the other fields. For PostgreSQL, `statements` is `null` when `pg_stat_statements` is not installed.

**Counters, not rates.** Counters are totals since the server's statistics were last reset. A rate is the difference between two readings; `udb stats` takes one. The Studio's monitor takes a reading every two seconds and draws the differences.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--json` | | off | Print the readings as JSON. |
| `--datasource` | `NAME` | every datasource | Only that datasource. A name the schema does not declare is an error. |
| `--url` | `URL` | from the environment | The connection URL. It names one server, so a schema with several datasources needs `--datasource NAME` with it. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every reading was printed. |
| `1` | The schema is invalid, a datasource's URL is missing, or a server cannot be reached or is refused: the error names the datasource, and no reading is printed. |
| `2` | Usage error. |

### Examples

```sh
udb stats examples/store/schema.udb
```

```text
datasource store
  server            PostgreSQL 19.0 (Debian 19.0-1.pgdg12+1)
  uptime            3m
  database          postgres (8.7 MiB)
  connections       1 of 100 (1 active, 0 idle, 0 idle in transaction)
  transactions      447 committed, 6 rolled back
  cache hit ratio   99.4%
  rows              3060 inserted, 289 updated, 208 deleted, 81051 fetched
  deadlocks         0
  temp files        0 B
  table             public._udb_migrations: ? rows, 80.0 KiB
  table             public.products: ? rows, 72.0 KiB
  table             public.stock_events: 0 rows, 40.0 KiB
  table             public.reviews: ? rows, 32.0 KiB
  table             public._udb_outbox: ? rows, 24.0 KiB
  table             public.categories: ? rows, 24.0 KiB
  table             public.customers: ? rows, 24.0 KiB
  table             public.orders: ? rows, 24.0 KiB
  table             public.order_items: ? rows, 16.0 KiB
  table             public.suppliers: ? rows, 16.0 KiB
                    … and 4 smaller tables (--json lists all)
datasource identity
  server            PostgreSQL 17.10
  uptime            3m
  database          postgres (7.5 MiB)
  connections       1 of 100 (1 active, 0 idle, 0 idle in transaction)
  transactions      97 committed, 2 rolled back
  cache hit ratio   97.6%
  rows              171 inserted, 11 updated, 0 deleted, 11197 fetched
  deadlocks         0
  temp files        0 B
  table             public._udb_migrations: ? rows, 32.0 KiB
  table             public.accounts: ? rows, 24.0 KiB
  table             public.logins: ? rows, 24.0 KiB
datasource tasks
  server            Redis 8.12.2 (master)
  uptime            0m
  memory            1.9 MiB used, 1.9 MiB peak, no limit
  clients           1 connected, 0 blocked
  commands          7 per second, 19 in all
  key hit ratio     0.0%
  keys              db0: 2
  expired, evicted  0, 0
  cpu               0.0s
```

```sh
udb stats examples/store/schema.udb --datasource tasks --json
```

```json
[
  {
    "datasource": "tasks",
    "stats": {
      "blocked_clients": 0,
      "connected_clients": 1,
      "cpu_seconds": 0.035097,
      "evicted_keys": 0,
      "expired_keys": 0,
      "hit_ratio": 0.0,
      "keys": {
        "db0": 2
      },
      "keyspace_hits": 0,
      "keyspace_misses": 3,
      "max_memory_bytes": null,
      "ops_per_second": 7,
      "peak_memory_bytes": 2036464,
      "provider": "redis",
      "role": "master",
      "total_commands": 20,
      "uptime_seconds": 3,
      "used_memory_bytes": 1976840,
      "version": "8.12.2"
    }
  }
]
```

### See also

- [`udb info`](#udb-info), [`udb cluster check`](/docs/cli/cluster), [Studio](/docs/studio)

## Limits

- These are the server's own counters. The host's CPU, memory and disk are not visible to a database connection and are not reported.
- There are no per-routine statistics.
