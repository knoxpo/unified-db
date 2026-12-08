# Store example

[schema.udb](schema.udb) and the files it imports define everything: tables, typed JSON,
search, vectors, a follow graph, a cache table, database logic (a function, two procedures,
five triggers), identifiers made by the built-in crypto plugin, and which clients to
generate. A TypeScript program and a Go program then run the
same steps against the same database and print the same lines.

| File | What it is |
| --- | --- |
| `schema.udb` | The models, the logic and the `generator` blocks |
| `types.udb` | Enums and JSON shapes, imported by `schema.udb` |
| `typescript/main.ts`, `go/main.go` | The two programs |
| `typescript/unified_db.ts`, `go/store/` | Generated clients, checked in |
| `expected.txt` | What both programs print |
| `run.sh` | Push, generate, run both, compare with `expected.txt` |

Needs Docker, Node 22.18+, Go 1.24+ and Rust (to build `udb`).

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
(which writes both clients from the `generator` blocks), installs the TypeScript dependency
once, and runs both programs. It exits non-zero if either output differs from
`expected.txt`. Running it again is fine: both programs start by clearing their rows.

## What it shows

- **Imports**: `import { OrderStatus, Tier, Address, Specs } from "./types.udb"`, and the
  built-in plugin `import { nanoid, objectId } from "udb:crypto"`.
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
- **Search** (`ts_rank`), **nearest neighbours** (pgvector cosine), **graph reach** over `Follows`.
- **Relations** in both directions, and a transaction that rolls back.

## Changing it

Edit `schema.udb`, then `udb diff schema.udb --url …` to see the SQL, and `run.sh` to apply it.
A function whose body changes is replaced in place and keeps its triggers; one whose
parameters or result change is dropped and made again. The editor shows mistakes in the
logic (an unknown field, a value of the wrong type, `new` in a delete trigger) as you type,
through `udb lsp`.
