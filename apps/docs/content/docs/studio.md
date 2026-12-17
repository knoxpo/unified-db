# Studio

`udb studio` starts a local web interface on every datasource of a schema: browse and change records, run SQL or Redis commands, watch each server's statistics, and see the tables as diagrams and as a graph. It serves `127.0.0.1` only and has no sign-in.

## Start it

```sh
udb studio schema.udb
udb studio schema.udb --port 0 --open
udb studio                      # uses schema.udb or udb/schema.udb of this directory
```

| Flag | Meaning |
| --- | --- |
| `--port PORT` | The port to listen on. Default 5555; `0` picks a free port. |
| `--open` | Also open the address in the browser. Without it the address is only printed. |

`--no-open` is still accepted from the time opening was the default; it does nothing.

Each datasource reads its connection URL from the variable its `url env("NAME")` names. A schema with one datasource and no `url`, or with no `datasource` block at all, uses `DATABASE_URL`. `udb studio` does not take `--url`. A variable that is not set does not stop the Studio from starting: the start message shows that datasource as `NAME is not set`, and its views report the error when used.

### Requirements

- **Bun.** The web interface runs on [Bun](https://bun.sh); `studio/README.md` says 1.3 or later. If `bun` does not start, `udb` says so and names the site to install it from.
- **The `studio/` directory.** `udb` looks for it in `UDB_STUDIO_DIR`, else in `studio/` of the checkout the binary was built from. A binary moved away from its checkout needs `UDB_STUDIO_DIR`.
- On first use `udb` runs `bun install --frozen-lockfile` in that directory.

The schema file is read before anything starts, so a mistake in it is reported in the terminal and not in a browser. It is read once: restart the Studio after changing the schema or an environment variable.

## How it is built

```text
browser ── POST /api/request, /api/stats ──▶ server.ts (Bun, 127.0.0.1)
                                                  │ one JSON line per request
                                                  ▼
                                      udb _studio-session FILE (Rust)
                                                  │
                                      PostgreSQL / Redis connections
```

- `studio/server.ts` builds the page in memory at start and serves it. It forwards a fixed list of actions (`sources`, `catalog`, `browse`, `query`, `insert`, `update`, `delete`, `graph`, `diagrams`) and the statistics request, and nothing else.
- `studio/bridge.ts` runs `udb _studio-session FILE`, a hidden command, and exchanges one line of JSON per request, one at a time. Two such processes run: one for the page's requests and one for statistics, so a long statement does not stall the charts. A process that fails, or takes more than two minutes on one request, is stopped and replaced. More than 32 requests waiting on one process are refused as busy.
- All database work is in `crates/udb/src/studio.rs`. It opens a connection to a datasource on first use and again after one breaks. A PostgreSQL server older than 17, or of a major version the datasource's `version` does not list, is refused there; a Redis server's version is not checked.

## Views

The sidebar lists the schema's datasources and, for the one selected, its tables or models. A PostgreSQL datasource has five views; a Redis one has Overview, Data and the console.

### Overview

The same readings as `udb stats`, asked for every two seconds and kept as five minutes of history in the page's memory (150 readings). Tabs watching one datasource share a reading.

- PostgreSQL: connections, transactions, rows, cache hits, size, replicas, per-table figures and, when `pg_stat_statements` is installed, the slowest statements. A datasource with a `cluster` block also gets the cluster reading: role, position, each standby and slot, and what differs from the schema. The comparison is made by `udb`; the page only words it.
- Redis: memory, commands, clients, key hits, keys and CPU time, from `INFO`.

These are the server's own counters. The host's CPU, memory and disk are not visible over a database connection and are not shown.

### Data

**PostgreSQL.** The tables come from the live catalog, not from the schema file, so tables udb did not create are listed too; a table is labelled with its model when the schema has one for it. A page is 25, 50 or 100 rows, up to page 10,000, sorted by a column you pick with nulls last; the primary key ends the order so pages do not overlap. Every value is shown as the text PostgreSQL prints, cut at 4,096 characters with the remainder counted. A second tab shows the table's columns: type, nullability and keys.

**Redis.** A model is the hashes under its key prefix. A page is found with `SCAN`, which has no order and no offset, so pages are counted from the start of the scan and a page looks through at most 20,000 keys; when it stops there, the page says so. Each row shows the key after the prefix, the remaining TTL in seconds, and the model's fields as stored.

### Editing records

The data view inserts, edits and deletes records. This is what `studio.rs` does for each:

**PostgreSQL**

- A record is found by its **whole primary key**. A table without one cannot be changed from the form; the error sends you to the SQL console.
- The form's values travel as one JSON parameter and PostgreSQL converts each to its column's type (`jsonb_populate_record`), so no statement spells a type or a value. Column names are checked against the catalog and quoted. A value is text or null; a `json` or `jsonb` column's text must be valid JSON.
- An insert with no values is `INSERT … DEFAULT VALUES`.
- The change runs in a transaction that is committed only if it changed **exactly one row**. Anything else is rolled back with `a change matched N rows, so nothing was changed`.
- Up to 100 rows selected on a page can be deleted together: one transaction, each key removing exactly its one row, or none goes. Selected rows can also be exported as CSV or JSON, built in the browser from what the page shows. In the CSV, a cell that a spreadsheet would run as a formula is prefixed with `'`.

**Redis**

- The key is the text after the model's prefix; the record is the hash at `prefix:key`.
- Insert refuses a key that exists and needs at least one field. It sets the fields with `HSET` and, when the model has `@@ttl`, sets that expiry with `EXPIRE`.
- Update refuses a key that is gone. Fields given as text are set with `HSET`, fields given as null are removed with `HDEL`. A field the model does not declare is refused.
- Delete is `DEL`. Several selected keys are deleted one by one, not atomically.
- These are plain Redis commands on the hash. They do not go through the datasource's function library, so nothing here updates the unique values or index entries that library keeps for the model.

Anything wider (several rows at once, a table without a primary key, a key or value longer than 4,096 characters) goes through the console.

### Console

**SQL console (PostgreSQL).** The text is sent as written, by the simple query protocol, so it may hold several statements. The result shown is the last statement's rows, at most 5,000 of them, or the number of rows affected. Nothing wraps it in a transaction and nothing undoes it. The editor completes keywords and the catalog's tables and columns.

**Command console (Redis).** One command a run. The line is split into words; `"…"` and `'…'` hold spaces, and inside double quotes `\"`, `\\`, `\n`, `\r` and `\t` are escapes. Commands that would change or block the connection the Studio shares are refused, with a pointer to `redis-cli`: `AUTH`, `CLIENT`, `HELLO`, `MONITOR`, `PSUBSCRIBE`, `PSYNC`, `QUIT`, `RESET`, `SELECT`, `SHUTDOWN`, `SSUBSCRIBE`, `SUBSCRIBE`, `SYNC`, `WAIT`. A list reply shows at most 5,000 items.

Up to 12 consoles a datasource and the last 50 runs are kept in the browser's local storage.

### Diagram (PostgreSQL)

Two tabs:

- **Database**: the live tables with their columns and foreign keys, and the enum types in use. udb's own tables (names starting `_udb_`) are left out. Clicking a table opens it in Data.
- **Schema file**: the diagrams `udb generate` would write for this datasource's part of the schema (entities, classes, use cases, sequences), as Mermaid text drawn in the page. They show the schema file, not the live database. See [Diagrams](/docs/diagrams).

### Graph (PostgreSQL)

Records and the foreign keys between them, from a start record or, without one, from a table's first rows. You choose 1 to 3 hops and whether to follow keys outbound (to the rows a record points at), inbound (to the rows that point at it) or both. The limits are fixed: 25 rows for each relationship of a record, 200 records, 5,000 result rows. When a limit cut the graph, it is marked partial.

The whole graph is read by one `WITH RECURSIVE` statement. The view shows that statement, with the start key written in as a quoted literal, so it runs as shown in the console. Beside it is the generated client's reading of the same graph in TypeScript and Go; that code nests records under relations and is not capped the same way, so the two agree in what they follow, not in shape.

The graph follows foreign keys only. It does not draw `@edge` traversals as such, and a Redis datasource has no graph view.

## Security model

Read this before running the Studio anywhere but your own machine.

- **Local only.** The server binds `127.0.0.1`. There is no option to bind another address.
- **No sign-in.** Nothing authenticates a user.
- **Host and Origin check.** Every request must carry the Studio's own `Host`. Every API call must also be a `POST` of `application/json` whose `Origin` is the Studio's own. A page of another site cannot state that origin, and a name rebound to this address does not have that host, so a web page you visit cannot drive the Studio.
- **That check does not stop local programs.** Any program or user on the same machine can send those headers. While the Studio runs they can read and change the schema's databases through it, with the access the Studio's connections hold and without knowing the connection URLs. Stop it when you are done, and do not run it on a shared machine.
- **URLs stay in the `udb` process.** Connection URLs are read from the environment by `udb _studio-session`. The Bun server and the browser receive the variable's name and whether it is set, never its value.
- **Page hardening.** Responses carry a Content Security Policy that allows only the Studio's own scripts, styles and connections and forbids framing by other sites, plus `no-store`, `nosniff` and `no-referrer`. Mermaid needs inline styles, so schema diagrams are drawn in a frame of their own with a separate policy.
- **Bounded input and output.** A request body is at most 512 KiB at the web server and one request line at most 1 MiB at the session. Results are capped as described above.
- **The console is unrestricted.** Whatever the connected role may do, the console may do.

## Limits

- No hosted Studio: it runs on the machine that holds the environment variables.
- No query language of its own, and no editing of the schema file.
- There are no component render tests for the page; the server, the bridge and pure helpers are tested with `bun test`, and the Rust side in `crates/udb/src/studio.rs` and `crates/udb/tests/studio.rs`.
- The repository's `README.md` lists "row editing in the Studio" under "Not built". That line is out of date: the code inserts, edits and deletes records as described above, and the same README says so in its Studio section.
