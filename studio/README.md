# Unified Studio

A local web interface on the datasources of a schema file. Start it with the command line:

```sh
udb studio schema.udb [--port PORT] [--no-open]
```

`udb` finds this directory (`UDB_STUDIO_DIR`, else `studio/` of the checkout it was built
from), runs `bun install` on first use, and starts `server.ts`. Needs Bun 1.3 or later.

## How it works

```
browser ── POST /api/request, /api/stats (bearer token) ──▶ server.ts (Bun, 127.0.0.1)
                                                             │ one JSON line per request
                                                             ▼
                                              udb _studio-session FILE (Rust)
                                                             │
                                              PostgreSQL / Redis connections
```

- `server.ts` builds the page in memory at start, serves it with a strict Content Security
  Policy, and checks Host, Origin and the launch token on every API call.
- `bridge.ts` runs `udb _studio-session` and exchanges one JSON line per request, one at a
  time. Two processes run: one for the page's requests and one for statistics, so a long
  statement does not stall the charts. A process that fails or takes over two minutes is
  stopped and replaced.
- All database work is in `crates/udb-pg/src/studio.rs`. Connection URLs are read there
  from each datasource's `url env("NAME")` variable and never sent to this directory's code.

## What it shows

| View    | PostgreSQL                                                                              | Redis                                           |
| ------- | --------------------------------------------------------------------------------------- | ----------------------------------------------- |
| Data    | a table's rows, sorted by a column, 25/50/100 a page                                    | the hashes under a model's key prefix, with TTL |
| Console | SQL; the last statement's rows                                                          | one command                                     |
| Monitor | connections, transactions, rows, cache hits, size, replicas, tables, slowest statements | memory, commands, clients, key hits, keys, CPU  |
| Diagram | tables and foreign keys                                                                 | –                                               |

## Limits

- No row-edit forms. Writes go through the console, run as written, and are not undone.
- A console result shows at most 5,000 rows, and one value at most 4,096 characters.
- Redis pages come from `SCAN`: no order, and a page looks through at most 20,000 keys.
- Redis commands that change or block the shared connection (`SELECT`, `AUTH`, `HELLO`,
  `SUBSCRIBE`, `MONITOR`, `CLIENT`, …) are refused; use `redis-cli` for them.
- The schema file is read at start. Restart the Studio after changing it or an environment
  variable.
- Charts keep five minutes of readings in the page's memory.
- `src/style.css` still carries rules of earlier views; they are unused, not harmful.

## Check

```sh
bun run check          # tsc
bun run format:check
bun test               # server and bridge with a stand-in database process; pure helpers
```

There are no component render tests. The Rust side is tested in `crates/udb-pg`
(`src/studio.rs`, `tests/studio.rs`).
