# info and stats

`udb info` prints a PostgreSQL server's version and whether the `vector` extension is available. `udb stats` prints what each datasource's server reports about itself. Both only read.

## udb info

```text
udb info
```

Connects to one PostgreSQL server and prints two lines:

```text
PostgreSQL 17.10
vector extension available: false
```

- The version is the server's `server_version_num`.
- `vector extension available` says whether the server has the pgvector extension to install (`pg_available_extensions`), which a schema with a `Vector` field needs. It does not say whether the extension is installed in this database; a push installs it when the schema asks for it.

It takes no schema file. The URL is `--url`, else `DATABASE_URL`. A datasource's `url env("NAME")` is not read, since no schema is.

```sh
udb info --url "$STORE_DATABASE_URL"
DATABASE_URL=postgres://localhost/app udb info
```

### Flags

| Flag | Meaning |
| --- | --- |
| `--url URL` | The connection URL; else `DATABASE_URL`. |
| `-h`, `--help` | Show the command's help. |

### Exit

`0` when the lines were printed. `1` when there is no URL (`no --url or DATABASE_URL`), the server cannot be reached, or it is older than PostgreSQL 17. `2` for a usage error.

`info` is for PostgreSQL only. For a Redis server, `udb stats` prints the version.

## udb stats

```text
udb stats [FILE] [--json]
```

Connects to every datasource of the schema, PostgreSQL and Redis, and prints one reading of each server's own counters. Nothing is written.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--json` | off | Print the readings as JSON. |
| `--datasource NAME` | every datasource | Only that datasource. A name the schema does not declare is an error. |
| `--url URL` | from the environment | The connection URL. It names one server, so a schema with several datasources needs `--datasource NAME` with it. |
| `-h`, `--help` | | Show the command's help. |

### Output

```sh
udb stats schema.udb
```

```text
datasource store
  server            PostgreSQL 17.10
  uptime            0m
  database          postgres (7.5 MiB)
  connections       1 of 100 (1 active, 0 idle, 0 idle in transaction)
  transactions      88 committed, 1 rolled back
  cache hit ratio   96.9%
  rows              182 inserted, 9 updated, 0 deleted, 9155 fetched
  deadlocks         0
  temp files        0 B
  table             public._udb_migrations: ? rows, 32.0 KiB
  table             public.products: ? rows, 32.0 KiB
  table             public.categories: ? rows, 24.0 KiB
datasource tasks
  server            Redis 8.12.2 (master)
  uptime            0m
  memory            1.9 MiB used, 1.9 MiB peak, no limit
  clients           1 connected, 0 blocked
  commands          16 per second, 34 in all
  key hit ratio     50.0%
  keys              db0: 2
  expired, evicted  0, 0
  cpu               0.2s
```

A schema with no `datasource` block is read as one PostgreSQL database named `default`.

### PostgreSQL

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

### Redis

From the server's `INFO`: version and role, uptime, memory used, peak and limit, connected and blocked clients, commands per second and in all, the key hit ratio, the number of keys per database, expired and evicted keys, and CPU seconds.

### Checks

A PostgreSQL server older than 17 is refused, as is one of a major version the datasource's `version` does not list. A Redis server's version is not checked against the datasource by `stats`.

### JSON

`--json` prints one array, an object per datasource:

```json
[
  {
    "datasource": "store",
    "stats": {
      "provider": "postgresql",
      "version": "17.10",
      "database": "postgres",
      "database_bytes": 7911091,
      "connections": { "active": 1, "idle": 0, "idle_in_transaction": 0, "max": 100, "total": 1 },
      "commits": 165,
      "rollbacks": 1,
      "cache_hit_ratio": 0.9999542773535732,
      "replicas": [],
      "tables": [],
      "statements": null
    }
  }
]
```

The object above is cut down. `stats.provider` is `postgresql` or `redis` and decides the other fields. `statements` is `null` when `pg_stat_statements` is not installed.

### Counters, not rates

Counters are totals since the server's statistics were last reset. A rate is the difference between two readings; `udb stats` takes one. The Studio's monitor takes a reading every two seconds and draws the differences.

### Examples

```sh
udb stats schema.udb
udb stats schema.udb --datasource tasks --json
udb stats --url postgres://localhost/app
```

### Exit

`0` when every reading was printed. `1` when the schema is invalid, a datasource's URL is missing, or a server cannot be reached or is refused: the error names the datasource, and no reading is printed. `2` for a usage error.

## Limits

- These are the server's own counters. The host's CPU, memory and disk are not visible to a database connection and are not reported.
- There are no per-routine statistics.
