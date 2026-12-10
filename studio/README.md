# Unified Studio

A local web interface on the datasources of a schema file. Start it with the command line:

```sh
udb studio schema.udb [--port PORT] [--open] [--token]
```

`udb` finds this directory (`UDB_STUDIO_DIR`, else `studio/` of the checkout it was built
from), runs `bun install` on first use, and starts `server.ts`. Needs Bun 1.3 or later.

## How it works

```
browser ── POST /api/request, /api/stats (bearer launch secret) ──▶ server.ts (Bun, 127.0.0.1)
                                                             │ one JSON line per request
                                                             ▼
                                              udb _studio-session FILE (Rust)
                                                             │
                                              PostgreSQL / Redis connections
```

- `server.ts` builds the page in memory at start, serves it with a strict Content Security
  Policy, and checks Host, Origin and the launch secret on every API call. The secret reaches the first page load in a meta tag, or with `--token` the printed address.
- `bridge.ts` runs `udb _studio-session` and exchanges one JSON line per request, one at a
  time. Two processes run: one for the page's requests and one for statistics, so a long
  statement does not stall the charts. A process that fails or takes over two minutes is
  stopped and replaced.
- All database work is in `crates/udb/src/studio.rs`. Connection URLs are read there
  from each datasource's `url env("NAME")` variable and never sent to this directory's code.

## What it shows

| View            | PostgreSQL                                                                                       | Redis                                           |
| --------------- | ------------------------------------------------------------------------------------------------ | ----------------------------------------------- |
| Data            | a table's rows, sorted by a column, 25/50/100 a page; insert, edit, delete one record            | the hashes under a model's key prefix, with TTL |
| Console         | SQL; the last statement's rows                                                                   | one command                                     |
| Monitor         | connections, transactions, rows, cache hits, size, replicas, tables, slowest statements          | memory, commands, clients, key hits, keys, CPU  |
| Diagram         | tables, foreign keys and the enums in use; udb's own tables are left out                         | –                                               |
| Schema diagrams | under Diagram → Schema file: entities, classes, use cases, sequences, drawn from the schema file | –                                               |
| Graph           | records and the foreign keys between them, with the statements read                              | –                                               |

## Limits

- Records are inserted, edited and deleted one at a time, found by their whole primary key (Redis: the key after the model's prefix). A table without a primary key, a key or value longer than 4,096 characters, and several rows at once are changed in the console, which runs as written and is not undone.
- The graph follows foreign keys from a start record, or from a table's first 25 rows: at most 3 hops, 25 rows for each relationship of a record, 200 records. It is read by one `WITH RECURSIVE` statement, shown as a preview that runs as written in the console. Beside it the preview shows the generated client's reading of the same graph, in TypeScript or Go: one `reach` a traversal the model declares over an edge model, first; then the records with their relations (`include`, or the Go loaders, which cover one hop). When the start model declares no traversal, the preview says so and shows `reach` on the models its relations lead to within the hops, with the hops that are left; for a model the graph ends on, as the step after it. The client nests records under relations and is not capped the same way, so the two are equivalent in what they follow, not in shape. PostgreSQL 19.0 has no `GRAPH_TABLE`, so there is no graph syntax to use instead. It does not draw `@edge` traversals as such and has no query language of its own.
- A console result shows at most 5,000 rows, and one value at most 4,096 characters.
- Rows selected on a page (up to 100) are deleted together, in one PostgreSQL transaction, or
  exported as CSV or JSON. Redis keys are deleted one by one.
- Consoles (up to 12 a datasource) and the last 50 runs are kept in the browser's storage.
- Schema diagrams are the Mermaid text `udb generate` writes, drawn by the `mermaid` package in a
  frame of its own (`/diagram-frame.html`): it alone allows inline styles, and may load this
  Studio's scripts and nothing else. They show the schema file, not the live database. Drag pans, the wheel or a pinch zooms at
  the pointer, and the bar has zoom and fit buttons.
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

There are no component render tests. The Rust side is tested in `crates/udb`
(`src/studio.rs`, `tests/studio.rs`).
