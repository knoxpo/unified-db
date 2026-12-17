# Store example

[schema.udb](schema.udb) and the files it imports define everything, across three databases:

| Datasource | Database | Holds |
| --- | --- | --- |
| `identity` | PostgreSQL 17 | accounts and how they sign in |
| `store` | PostgreSQL 19 with pgvector | the store: tables, typed JSON, search, vectors, a graph of four edges, database logic (a function, two procedures, five triggers, three actions), access rules for three roles, identifiers made by the built-in crypto plugin |
| `tasks` | Redis 8 | background tasks and caches of every kind, as keys, some with an expiry |

Each model says where it lives with `model Name in source`. A TypeScript program, a Go
program and a Rust program run the same steps against the `store` database and print the
same lines; a second
TypeScript program, `typescript/sources.ts`, uses all three together.

| File | What it is |
| --- | --- |
| `schema.udb` | The `generator` blocks and the imports that make up the schema |
| `sources.udb` | The three `datasource` blocks |
| `identity.udb` | `Account` and `Login`, in `identity` |
| `tasks.udb` | `Task`, `SessionCache`, `ProductCache` and `RateLimit`, in `tasks`: one Redis hash per row, `@@ttl` on the caches |
| `types.udb` | Enums and JSON shapes |
| `access.udb` | Roles, and the enum of role names a customer's `role` column holds |
| `models.udb` | `auth from Customer` (who a request runs as), the tables, their graph edges and the access rules on each: they refer to one another, so they share a file |
| `storage.udb` | A partitioned history table |
| `logic.udb` | The function, procedures, triggers and actions, each a `fn` |
| `typescript/main.ts`, `go/main.go`, `rust/src/main.rs` | The three programs over `store` |
| `typescript/sources.ts` | One program over all three datasources |
| `typescript/unified_db_identity.ts`, `unified_db_store.ts`, `unified_db_tasks.ts` | A generated client per datasource; the `tasks` one is a key-value client |
| `typescript/unified_db.ts` | Generated: `createClient({ identity, store, tasks })` opens the three together |
| `go/store/unified_db.go` | The generated Go client, of `store` alone (`datasources "store"` on its generator) |
| `rust/db/` | The generated Rust crate `store_db`, one module per datasource it names: `src/store.rs` (PostgreSQL) and `src/tasks.rs` (Redis). `Cargo.toml`, `src/runtime.rs` and `src/runtime_kv.rs` are written once and then this project's own |
| `bench.sh`, `go/bench/main.go`, `rust/src/bin/bench.rs` | The same statements timed through the Go and the Rust client |
| `typescript/runtime/`, `typescript/adapters/`, `go/store/unified_db_runtime.go` | The runtime and the database adapters, written once by `udb generate` and then this project's own code: no client package is installed |
| `diagrams/` | The schema drawn by `udb generate`: `er.mmd`, `class.mmd`, `usecase.mmd` and a `sequence-MODEL.mmd` per model with access rules (Mermaid), and the same as pages of `schema.drawio` |
| `expected.txt` | What the three store programs print |
| `expected-sources.txt` | What `sources.ts` prints |
| `run.sh` | Push, generate, run all three, compare with the expected files |

Needs Docker, Node 22.18+, Go 1.24+ and Rust (to build `udb`, and for the Rust program). Bun, when installed, runs the TypeScript program a second time on its built-in driver.

## Run it

Start the three servers: PostgreSQL 17, PostgreSQL 19 with pgvector (the store has a
`Vector` field) and Redis 8.

```bash
docker run -d --name udb-identity -e POSTGRES_PASSWORD=example -p 127.0.0.1:55461:5432 postgres:17-alpine
```

```bash
docker run -d --name udb-store -e POSTGRES_PASSWORD=example -p 127.0.0.1:55460:5432 pgvector/pgvector:pg19
```

```bash
docker run -d --name udb-tasks -p 127.0.0.1:55462:6379 redis:8
```

Then, from the repository root:

```bash
IDENTITY_DATABASE_URL=postgres://postgres:example@127.0.0.1:55461/postgres STORE_DATABASE_URL=postgres://postgres:example@127.0.0.1:55460/postgres TASKS_REDIS_URL=redis://127.0.0.1:55462 examples/store/run.sh
```

Each datasource names its own variable with `url env("NAME")`, and its `version` refuses a
PostgreSQL server of another major version. `udb push schema.udb` pushes `store` and
`identity` in turn, each in its own transaction (`--datasource store` picks one); nothing is
pushed to Redis.

`run.sh` builds `udb` if needed, runs `udb push schema.udb`, runs `udb generate schema.udb`
(which writes the clients and the diagrams from the `generator` blocks), installs `pg` and `redis` for the
adapters once, and runs the store program in TypeScript on Node, again on Bun with `UDB_ADAPTER=bun`
when Bun is installed, in Go and in Rust, then `sources.ts`. It exits non-zero if any output differs from
its expected file. Running it again is fine: the programs start by clearing their rows.

## What it shows

- **Several datasources**: three `datasource` blocks in `sources.udb`, and `in identity`, `in
  store` or `in tasks` on every model. Each database gets its own models and, of the shared
  enums and roles, only those its models use. A relation, a rule or a routine never reaches
  into another datasource: `Account.customerId` is a plain column holding a store customer's
  id, and `sources.ts` follows it itself. A model may use only what its datasource supports:
  an `@@index` on a `tasks` model, or `@@ttl` on a `store` one, is refused when the schema
  is read.
- **Redis as keys**: `Task` stays until deleted; `SessionCache`, `ProductCache` and
  `RateLimit` expire 1800, 300 and 60 seconds after their last write. The client has `get`,
  `set`, `delete`, `ttl` and `expire`, by key only, and refuses a value that is not one of an
  enum's before sending it.
- **Imports**: the schema is nine files. An imported declaration brings what it needs, so
  `schema.udb` imports only `Customer` (which brings every model it reaches, their types
  and the roles and `auth` their rules use), the storage tables, the routines and the roles
  the clients run as. `models.udb` uses the built-in plugin: `import { objectId } from
  "udb:crypto"` (it also offers `nanoid()`).
- **Typed JSON**: `Address` and `Specs` are checked by the database; `weightG: 0` is refused.
  `Specs` ends with `[attribute] Text`, so a product may carry other text attributes, such as
  the bolt's `thread`.
- **Database-made identifiers**: an order's `ref` is `@default(objectId())`, filled by
  PostgreSQL with a function the crypto plugin defines in the schema language.
- **Logic in the schema language**, compiled to PL/pgSQL by `udb push`:
  - `orderTotal` (function), called from the clients as `orderTotal(db, { orderId: 100 })` / `db.OrderTotal(ctx, 100)`;
  - `restock` and `payOrder` (procedures), which raise a message the caller receives as written;
  - `touchProduct`, `auditStock`, `keepOrderTotal`, `checkRating`, `promoteGold` (triggers):
    a stamp, an audit row per stock change, a total kept in step with items, a refused
    rating, and a customer promoted once paid orders reach 1000 cents.
- **Actions**, named operations a client runs: `ordersOf` returns rows
  (`ordersOf(db, { customerId: 1 })` / `db.OrdersOf(ctx, 1)`); `signIn` reads the customer in the store
  and writes the session to Redis, and `signOut` deletes it (`sources.ts`). The store commits
  first and Redis is written after it: the two are not one transaction.
- **A graph of four edges**, each an edge model with `@edge(from, …)` and `@edge(to, …)` ends:
  `Follows` (customer to customer), `Wishes` (customer to product), `Pairs` (product to its
  add-ons) and `Supplies` (supplier to product, with `leadDays`). The models at the ends
  declare traversal fields such as `following Customer[] @edge(Follows.followee)`, and the
  clients walk them: `db.customer.reach.following([1], { hops: 2 })` /
  `db.ReachCustomerFollowing(ctx, 1, 2)`. An edge between two models is walked one step.
- **Partitions**: `StockEvent` is stored one month per piece (`@@partition(range: at, every:
  month, ahead: 3, keep: 24)`); `udb partitions schema.udb` keeps the window current.
- **Search** (`ts_rank`) and **nearest neighbours** (pgvector cosine).
- **Relations** in both directions, and a transaction that rolls back.

- **Access rules**: roles `customer`, `staff` and `admin` (which inherits staff), and
  `auth from Customer { userId = id  role = role }`: who a request runs as is a customer row,
  and its `role` column says which role. Rules: `@@allow` on customers, products and orders, a
  `policy` block on reviews, and `@deny(read, customer)` on `Product.cost`. The programs pass
  only the id, `db.as({ userId: 1 }, …)` (Go: `db.As(ctx, store.Auth{UserId: 1}, …)`); the
  client reads that customer's role in the same transaction, then switches to it. Ann sees only
  her own order and customer row, may create an order and a review only for herself, and
  cannot read costs; Dee, whose role is `admin`, sees every order; staff (and so admin) may not
  change anyone's role, since `role` carries `@deny(update, staff)`; an id with no customer is
  refused. To have the program pass the role itself, write `auth { userId Int }` instead. The
  programs' own connection is not restricted. PostgreSQL roles belong to the whole server, so
  two copies of this example on one server share them.

## Changing it

Edit the `.udb` files, then `udb diff schema.udb --url …` to see the SQL, and `run.sh` to apply it.
A function whose body changes is replaced in place and keeps its triggers; one whose
parameters or result change is dropped and made again. The editor shows mistakes in the
logic (an unknown field, a value of the wrong type, `new` in a delete trigger) as you type,
through `udb lsp`.
