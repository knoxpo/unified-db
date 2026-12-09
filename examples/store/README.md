# Store example

[schema.udb](schema.udb) and the files it imports define everything: tables, typed JSON,
search, vectors, a graph of four edges, a cache table, database logic (a function, two procedures,
five triggers), access rules for three roles, identifiers made by the built-in crypto plugin, and which clients to
generate. A TypeScript program and a Go program then run the
same steps against the same database and print the same lines.

| File | What it is |
| --- | --- |
| `schema.udb` | The `generator` blocks and the imports that make up the schema |
| `types.udb` | Enums and JSON shapes |
| `access.udb` | Roles, and the enum of role names a customer's `role` column holds |
| `models.udb` | `auth from Customer` (who a request runs as), the tables, their graph edges and the access rules on each: they refer to one another, so they share a file |
| `storage.udb` | A partitioned history table and an in-memory cache |
| `logic.udb` | The function, procedures and triggers |
| `typescript/main.ts`, `go/main.go` | The two programs |
| `typescript/unified_db.ts`, `go/store/unified_db.go` | Generated clients, rewritten by each `udb generate` |
| `typescript/runtime/`, `typescript/adapters/`, `go/store/unified_db_runtime.go` | The runtime and the database adapters, written once by `udb generate` and then this project's own code: no client package is installed |
| `diagrams/` | The schema drawn by `udb generate`: `er.mmd`, `class.mmd`, `usecase.mmd` and a `sequence-MODEL.mmd` per model with access rules (Mermaid), and the same as pages of `schema.drawio` |
| `expected.txt` | What both programs print |
| `run.sh` | Push, generate, run both, compare with `expected.txt` |

Needs Docker, Node 22.18+, Go 1.24+ and Rust (to build `udb`). Bun, when installed, runs the TypeScript program a second time on its built-in driver.

## Run it

Start PostgreSQL with pgvector (the schema has a `Vector` field):

```bash
docker run -d --name udb-store -e POSTGRES_PASSWORD=example -p 127.0.0.1:55460:5432 pgvector/pgvector:pg17
```

Then, from the repository root:

```bash
DATABASE_URL=postgres://postgres:example@127.0.0.1:55460/postgres examples/store/run.sh
```

`run.sh` builds `udb` if needed, runs `udb push schema.udb`, runs `udb generate schema.udb`
(which writes both clients and the diagrams from the `generator` blocks), installs `pg` for the node-postgres
adapter once, and runs the TypeScript program on Node, again on Bun with `UDB_ADAPTER=bun`
when Bun is installed, and the Go program. It exits non-zero if any output differs from
`expected.txt`. Running it again is fine: both programs start by clearing their rows.

## What it shows

- **Imports**: the schema is six files. An imported declaration brings what it needs, so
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
  - `orderTotal` (function), called from the clients as `db.fn.orderTotal(100)` / `db.OrderTotal(ctx, 100)`;
  - `restock` and `payOrder` (procedures), which raise a message the caller receives as written;
  - `touchProduct`, `auditStock`, `keepOrderTotal`, `checkRating`, `promoteGold` (triggers):
    a stamp, an audit row per stock change, a total kept in step with items, a refused
    rating, and a customer promoted once paid orders reach 1000 cents.
- **A graph of four edges**, each an edge model with `@edge(from, …)` and `@edge(to, …)` ends:
  `Follows` (customer to customer), `Wishes` (customer to product), `Pairs` (product to its
  add-ons) and `Supplies` (supplier to product, with `leadDays`). The models at the ends
  declare traversal fields such as `following Customer[] @edge(Follows.followee)`, and the
  clients walk them: `db.customer.reach("following", [1], { hops: 2 })` /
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
