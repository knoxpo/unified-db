# The store example

`examples/store` is one schema over three databases: accounts in PostgreSQL 17, a store in PostgreSQL 19 with pgvector, and tasks and caches in Redis 8. This walkthrough follows its two PostgreSQL datasources from the schema files to the tables, then to the TypeScript and Go programs that use them.

The Redis side of the same example is in [Redis](/docs/redis).

## The files

| File | What it holds |
| --- | --- |
| `schema.udb` | the `generator` blocks and the imports that make up the schema |
| `sources.udb` | the three `datasource` blocks |
| `types.udb` | enums and JSON shapes: `OrderStatus`, `Tier`, `Address`, `Specs` |
| `access.udb` | the roles `customer`, `staff`, `admin`, and the enum a customer's `role` column holds |
| `models.udb` | `auth from Customer`, the store's tables, four graph edges and the rules on each |
| `storage.udb` | `StockEvent`, a table partitioned by month |
| `logic.udb` | a function, two procedures, five triggers and three actions |
| `identity.udb` | `Account` and `Login`, in the `identity` datasource |
| `tasks.udb` | four Redis models |
| `typescript/main.ts`, `go/main.go` | the same program twice, over `store` |
| `typescript/sources.ts` | one program over all three datasources |
| `expected.txt`, `expected-sources.txt` | what the programs must print |
| `run.sh` | push, generate, run, compare |

The two PostgreSQL datasources:

```udb
// Who can sign in: PostgreSQL 17.
datasource identity {
  provider "postgresql"
  version  "17"
  url      env("IDENTITY_DATABASE_URL")
}

// The store itself: PostgreSQL 19 with the pgvector extension.
datasource store {
  provider "postgresql"
  version  "19"
  url      env("STORE_DATABASE_URL")
}
```

Every model says where it lives: `model Customer in store`, `model Account in identity`. `udb validate` checks the whole schema offline and reports each datasource:

```sh
udb validate examples/store/schema.udb
```

```text
-- datasource store
examples/store/schema.udb: valid for PostgreSQL, 12 tables
-- datasource identity
examples/store/schema.udb: valid for PostgreSQL, 2 tables
examples/store/schema.udb: datasource tasks: valid for Redis, 4 models stored as keys
```

## Run it

You need Docker, Node 22.18 or later, Go 1.24 or later, and Rust to build `udb`. Bun is optional.

Start the three servers. The store needs the pgvector image, because `Product` has a `Vector` field.

```sh
docker run -d --name udb-identity -e POSTGRES_PASSWORD=example -p 127.0.0.1:55461:5432 postgres:17-alpine
docker run -d --name udb-store -e POSTGRES_PASSWORD=example -p 127.0.0.1:55460:5432 pgvector/pgvector:pg19
docker run -d --name udb-tasks -p 127.0.0.1:55462:6379 redis:8
```

Then, from the repository root, give each datasource the variable its block names and run the script:

```sh
IDENTITY_DATABASE_URL=postgres://postgres:example@127.0.0.1:55461/postgres \
STORE_DATABASE_URL=postgres://postgres:example@127.0.0.1:55460/postgres \
TASKS_REDIS_URL=redis://127.0.0.1:55462 \
examples/store/run.sh
```

`run.sh` does this:

1. Builds `udb` if `target/debug/udb` is not there.
2. `udb push schema.udb`: each PostgreSQL datasource in its own transaction, then the Redis datasource.
3. `udb generate schema.udb`: the clients and diagrams the `generator` blocks name.
4. Installs the `pg` and `redis` packages for the TypeScript adapters, once.
5. Runs `typescript/main.ts` on Node, again on Bun when Bun is installed, `go/main.go`, and `typescript/sources.ts`.
6. Compares each program's output with its expected file, and exits non-zero if any differs.

Running it again is fine: a push of an unchanged schema plans nothing, and the programs start by deleting their rows.

Because `version "19"` is in the `store` block, pointing `STORE_DATABASE_URL` at the PostgreSQL 17 server is refused before anything is read: ``the server is PostgreSQL 17; the schema's datasource `store` is for version 19 only``.

## What the push creates

### In `identity`

Two tables, `accounts` and `logins`, the enum type `"LoginMethod"`, the unique indexes `accounts_email_key` and `logins_account_id_method_key`, and one foreign key from `logins.account_id` to `accounts.id` with `ON DELETE CASCADE`. No roles and no routines: a datasource gets only what its own models use.

`Account.customerId` is a plain `bigint` column. The customer is in another database, so no foreign key reaches it and nothing checks it. `sources.ts` follows it by hand: it reads the account, then asks `store` for that customer.

### In `store`

| Kind | Objects |
| --- | --- |
| Extensions | `vector`, for `Product.embedding`; `pgcrypto`, for `objectId()` |
| Enum types | `"OrderStatus"`, `"Tier"`, `"CustomerRole"` |
| Tables | `customers`, `categories`, `products`, `orders`, `order_items`, `reviews`, `suppliers`, `follows`, `wishes`, `pairs`, `supplies`, `stock_events` |
| Also a table | `_udb_outbox`, because `signIn` and `signOut` queue Redis writes |
| Partitions | `stock_events_default` and one per month: the current month and three ahead |
| Checks | `price >= 0 AND stock >= 0` on products, `lead_days > 0` on supplies, and the JSON shape of `customers.address` and `products.specs` |
| Indexes | plain ones on foreign key columns; `products_weight` on a JSON value; `product_text` for search; `products_embedding` for vectors; unique `customers_email_key`, `products_sku_key` |
| Functions | `objectId`, `orderTotal`, the actions `signIn`, `signOut`, `ordersOf`, and five trigger functions |
| Procedures | `restock`, `payOrder` |
| Triggers | `touchProduct`, `auditStock` on products; `keepOrderTotal` on order items; `checkRating` on reviews; `promoteGold` on orders |
| Roles | `customer`, `staff`, `admin`, with `staff` granted to `admin` |
| Row-level security | on `customers`, `products`, `orders` and `reviews`, with their policies and grants |

To read the exact statements before running them:

```sh
STORE_DATABASE_URL=… IDENTITY_DATABASE_URL=… TASKS_REDIS_URL=… udb diff examples/store/schema.udb
```

To read what one routine becomes, with no server at all:

```sh
udb explain examples/store/schema.udb payOrder
```

Each row of that table is explained on its own page: tables, checks and partitions in [Schema and push](/docs/postgresql/schema-and-push), roles and policies in [Access rules](/docs/postgresql/access-rules), routines in [Functions and triggers](/docs/postgresql/functions-and-triggers), the three special indexes and the edges in [Search, vectors and edges](/docs/postgresql/search-vectors-and-edges).

The roles belong to the whole server. Two copies of this example in two databases of one server share `customer`, `staff` and `admin`.

## Calling it

`udb generate` writes a client per datasource. The TypeScript generator writes `unified_db_store.ts` and `unified_db_identity.ts`, plus `unified_db.ts`, which opens all three datasources together. The Go generator names `datasources "store"`, so `go/store/unified_db.go` is a client of the store alone. The runtime and the database adapters are written once into your project; no client package is installed. See [TypeScript client](/docs/clients/typescript) and [Go client](/docs/clients/go).

### Connect

::tabs client

::tab TypeScript

```ts
import { createClient, orderTotal, ordersOf, payOrder, restock } from "./unified_db_store.ts";
import { nodePostgres } from "./adapters/node-postgres.ts";

const db = await createClient(nodePostgres(process.env.STORE_DATABASE_URL!));
```

::tab Go

```go
import (
	"database/sql"
	"os"

	"store-example/store"

	_ "github.com/jackc/pgx/v5/stdlib"
)

conn, err := sql.Open("pgx", os.Getenv("STORE_DATABASE_URL"))
db := store.New(conn)
```

::end-tabs

### Rows, defaults and a check

A customer's `tier` and `created_at` are filled by column defaults. A product's `specs` must have the shape of the `Specs` type, and PostgreSQL refuses one that does not.

::tabs client

::tab TypeScript

```ts
await db.customer.create({
  data: { id: 1, email: "ann@example.com", name: "Ann", address: { street: "1 Main St", city: "Pune", country: "XX" } },
});

await db.product.create({
  data: { id: 9, categoryId: 2, sku: "X", name: "x", description: "x", price: 1, stock: 1, specs: { weightG: 0 } },
}); // throws: weightG has @min(1)
```

::tab Go

```go
_, err := db.Customer.Create(ctx, store.CustomerCreate{
	Id: 1, Email: "ann@example.com", Name: "Ann",
	Address: store.Address{Street: "1 Main St", City: "Pune", Country: "XX"},
})

_, err = db.Product.Create(ctx, store.ProductCreate{
	Id: 9, CategoryId: 2, Sku: "X", Name: "x", Description: "x", Price: 1, Stock: 1,
	Specs: store.Specs{WeightG: 0},
}) // err: weightG has @min(1)
```

::end-tabs

```text
bad specs: new row for relation "products" violates check constraint "products_chk_98c2304d"
customers: Ann standard, Bob standard, Cy standard
```

### A function, a procedure and the triggers behind them

Creating order items fires `keepOrderTotal`, which writes the order's total. `orderTotal` computes the same number on request.

::tabs client

::tab TypeScript

```ts
await db.order.create({ data: { id: 100, customerId: 1 } });
await db.orderItem.createMany({
  data: [
    { orderId: 100, productId: 1, qty: 10, unitPrice: 25 },
    { orderId: 100, productId: 3, qty: 1, unitPrice: 1500 },
  ],
});

(await db.order.findUnique({ where: { id: 100 } }))?.total; // 1750, from the trigger
await orderTotal(db, { orderId: 100 });                     // 1750, from the function

await restock(db, { productId: 1, amount: 50 });
await restock(db, { productId: 1, amount: 0 });             // throws: restock amount must be positive
await payOrder(db, { orderId: 100 });
```

::tab Go

```go
_, err = db.Order.Create(ctx, store.OrderCreate{Id: 100, CustomerId: 1})
_, err = db.OrderItem.Create(ctx, store.OrderItemCreate{OrderId: 100, ProductId: 1, Qty: 10, UnitPrice: 25})
_, err = db.OrderItem.Create(ctx, store.OrderItemCreate{OrderId: 100, ProductId: 3, Qty: 1, UnitPrice: 1500})

total, err := db.OrderTotal(ctx, 100) // *int64: 1750

err = db.Restock(ctx, 1, 50)
err = db.Restock(ctx, 1, 0)          // err: restock amount must be positive
err = db.PayOrder(ctx, 100)
```

::end-tabs

```text
order total from trigger: 1750
order total from function: 1750
order ref: 24, true
restock 0: restock amount must be positive
order 100: paid
stock: Steel bolt M6 140, Claw hammer 9
stock events: -10, -1, 50
ann tier: gold
pay again: only a pending order can be paid
```

One `CALL public."payOrder"(100)` did all of this in one transaction: it took the items out of stock, and each stock change fired `auditStock`, which wrote a `stock_events` row; it marked the order paid, which fired `promoteGold`, which made Ann `gold` because her paid orders reached 1000 cents. `order ref` is the length of the `ref` column, filled by PostgreSQL with `objectId()`: 24 hex digits.

### Search, nearest neighbours and the graph

::tabs client

::tab TypeScript

```ts
await db.product.search("product_text", "hammer or bolt", 5);
await db.product.nearest("embedding", [1, 0, 0], { limit: 2 });
await db.customer.reach.following([1], { hops: 2 });
```

::tab Go

```go
hits, err := db.Product.Search(ctx, "product_text", "hammer or bolt", 5)
near, err := db.Product.Nearest(ctx, store.ProductCols.Embedding, store.Vector{1, 0, 0}, store.Cosine, 2, store.Cond{})
reached, err := db.ReachCustomerFollowing(ctx, 1, 2)
```

::end-tabs

```text
search: Steel bolt M6, Claw hammer
nearest: Steel bolt M6 0.000, Wood screw 4x40 0.006
ann reaches: Bob, Cy
```

### As a customer

Outside `as`, the program's login sees everything. Inside it, the request runs as the role in that customer's row, and PostgreSQL applies the rules.

::tabs client

::tab TypeScript

```ts
await db.as({ userId: 1 }, (tx) => tx.order.findMany({ orderBy: { id: "asc" } })); // Ann's orders only
await db.as({ userId: 1 }, (tx) => tx.order.create({ data: { id: 101, customerId: 2 } })); // throws: not her own
```

::tab Go

```go
err = db.As(ctx, store.Auth{UserId: 1}, func(tx *store.DB) error {
	orders, err := tx.Order.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.OrderCols.Id.Asc()}})
	// Ann's orders only
	return err
})
```

::end-tabs

```text
ann sees orders: 100
order for bob as ann refused: true
ann sees customers: Ann
cost hidden from ann: true
admin sees orders: 100, 101
admin makes ann an admin refused: true
unknown customer refused: true
```

### A transaction, and an action

A transaction that throws changes nothing. An action is a named operation the schema declares, run in the database in one call.

::tabs client

::tab TypeScript

```ts
await db
  .transaction(async (tx) => {
    await tx.product.update({ where: { id: 1 }, data: { price: 1 } });
    throw new Error("changed my mind");
  })
  .catch(() => {});

await ordersOf(db, { customerId: 1 });
```

::tab Go

```go
_ = db.Tx(ctx, func(tx *store.DB) error {
	if _, err := tx.Product.Update(ctx, store.ProductCols.Id.Eq(1), store.ProductCols.Price.Set(1)); err != nil {
		return err
	}
	return errors.New("changed my mind")
})

orders, err := db.OrdersOf(ctx, 1)
```

::end-tabs

```text
price after rollback: 25
ann orders by action: 100, 101
```

`sources.ts` runs the other two actions. `signIn` reads the customer in `store` and queues a session for Redis; the session is written after `store` commits. The two are not one transaction.

## Statistics and the Studio

`udb stats examples/store/schema.udb` prints what each of the three servers reports about itself: for PostgreSQL, connections, transactions, cache hit ratio, sizes, per-table figures and, with `pg_stat_statements` installed, the slowest statements.

`udb studio examples/store/schema.udb` opens a local web interface on all three datasources to browse rows, run SQL and watch the same statistics; see [Studio](/docs/studio).

## Changing it

Edit a `.udb` file, run `udb diff examples/store/schema.udb` with the three variables set to read the SQL, then `run.sh` to apply it and check the programs still print the expected lines. A routine whose body changes is replaced in place and keeps its triggers; one whose parameters or result change is dropped and created again.
