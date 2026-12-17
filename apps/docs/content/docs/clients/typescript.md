# TypeScript client reference

The generated TypeScript client is one module per datasource: a typed model API over PostgreSQL, or a key-value store API over Redis. It runs on runtime and adapter files that `udb generate` copies into the project, so no client package is installed.

This page lists every exported function, class member and model method of the client, one entry each. Signatures are copied from the code `udb generate` writes for `examples/store`. Where Go has the same entry, its example sits in a second tab; the full Go reference is [its own page](/docs/clients/go). Generator blocks, the files written and concepts shared by both clients are on [the overview](/docs/clients).

The examples use the `examples/store` schema: a PostgreSQL datasource `store` (models `Customer`, `Category`, `Product`, `Order`, `OrderItem`, `Review`, `Supplier`, `StockEvent` and the edge models `Follows`, `Wishes`, `Pairs`, `Supplies`), a PostgreSQL datasource `identity`, and a Redis datasource `tasks` (models `Task`, `SessionCache`, `ProductCache`, `RateLimit`).

## Requirements

- The runtime is TypeScript source that is imported directly (`import … from "./unified_db.ts"`). The runtime's own `package.json` asks for Node 22.18 or later; Bun runs it too.
- The runtime needs `JSON.rawJSON` and source access in `JSON.parse`, which it uses to keep 64-bit integers exact. Without them `runtime/values.ts` throws when it is loaded: `the unified-db runtime needs JSON.rawJSON and JSON.parse source access (Node 22+, Bun 1.2+)`.
- Each adapter imports its driver. Install the one you use: `pg` for `node-postgres`, `postgres` for `postgres-js`, `redis` for `node-redis`. The `bun` adapter uses Bun's built-in `SQL` and needs nothing.

## Adapters

An adapter wraps one driver connection. The files are in `adapters/`, written once by `udb generate`, and yours to edit. Connection URLs come from the program, never from a generated file.

### `nodePostgres()`

A PostgreSQL adapter over one `pg` client.

```ts
export async function nodePostgres(connection: string | pg.ClientConfig): Promise<Adapter>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `connection` | `string \| pg.ClientConfig` | A PostgreSQL URL or a `pg` client configuration. |

**Returns** a connected `Adapter`. The adapter swallows the client's `error` event, so a dropped connection fails the next query and does not crash the process.

```ts
import { nodePostgres } from "./adapters/node-postgres.ts";
const adapter = nodePostgres(process.env.STORE_DATABASE_URL!);
```

### `bunSql()`

A PostgreSQL adapter over Bun's built-in `SQL`.

```ts
export async function bunSql(url: string): Promise<Adapter>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `url` | `string` | A PostgreSQL URL. |

**Returns** a connected `Adapter` on one connection (`max: 1`, no idle or lifetime limit). Once that connection closes, every later query fails with `the database connection was closed; connect again`.

Bun's `SQL` returns binary results without type information, so this adapter runs statements over the simple query protocol. Each parameter is written into the statement as an `E'…'` literal with backslashes and quotes doubled. Each distinct statement is described once with `PREPARE` for its result types (one extra round trip the first time it is seen), and a statement that returns rows is wrapped so that each row also carries its column names.

### `postgresJs()`

A PostgreSQL adapter over `postgres` (postgres.js). Written when the generator block names `postgres-js`, or when it sets no `adapters` and the client holds a PostgreSQL datasource. `examples/store` names its adapters and does not write this one.

```ts
export async function postgresJs(url: string, options: postgres.Options<{}> = {}): Promise<Adapter>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `url` | `string` | A PostgreSQL URL. |
| `options` | `postgres.Options<{}>` | postgres.js options. `max`, `max_lifetime`, `idle_timeout` and `onclose` are ignored: the adapter keeps one connection that is never recycled. |

### `nodeRedis()`

A Redis adapter over a connected node-redis client.

```ts
export function nodeRedis(client: Client): RedisAdapter;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `client` | node-redis `Client` | A client on which `connect()` has resolved. |

```ts
import { createClient as redis } from "redis";
import { nodeRedis } from "./adapters/node-redis.ts";
const adapter = nodeRedis(await redis({ url: process.env.TASKS_REDIS_URL! }).connect());
```

### `Adapter` and `RedisAdapter`

The interfaces an adapter implements. An adapter for another driver is a new file of the same shape.

```ts
export interface Result {
  columns: { name: string; type: number }[];
  rows: (string | null)[][];
  /** Rows the statement inserted, updated or deleted, or returned. */
  affected: number;
}
export interface Adapter {
  query(sql: string, params: (string | null)[]): Promise<Result>;
  close(): Promise<void>;
}
export interface RedisAdapter {
  /** Runs one command, such as `["FCALL", name, "0", …]`, and resolves to its reply. */
  command(args: string[]): Promise<unknown>;
  /** Runs the commands as one MULTI/EXEC transaction and resolves to their replies. */
  multi(commands: string[][]): Promise<unknown[]>;
  close(): void;
}
```

A PostgreSQL adapter is one connection that runs one statement at a time. Parameters arrive as PostgreSQL text, and every value comes back as text with its column's type OID; the runtime reads the text itself, so 64-bit integers, decimals and microseconds are the same on every driver. A failed statement must throw an error whose `code` is the five-character SQLSTATE.

At connect the runtime sets the session up once: UTC, ISO date and interval styles, hex `bytea`, and a tenant's search path.

## Creating a client

### `createClient()` (PostgreSQL)

Opens the client of one PostgreSQL datasource. Exported by `unified_db_NAME.ts` (or `unified_db.ts` when the generator holds one datasource).

```ts
// unified_db_store.ts
export async function createClient(
  adapter: Adapter | Promise<Adapter>,
  options: { tenant?: string; redis?: rt.RedisAdapter | Promise<rt.RedisAdapter> } = {},
): Promise<UnifiedDb>;

// unified_db_identity.ts
export async function createClient(adapter: Adapter | Promise<Adapter>, options: { tenant?: string } = {}): Promise<UnifiedDb>;
```

| Option | Generated when | Type | Description |
| --- | --- | --- | --- |
| `tenant` | always | `string` | `@@tenant` models read and write that tenant's tables (schema `t_TENANT`). 1 to 40 lower-case letters, digits and underscores, starting with a letter. Set for the whole session: one client serves one tenant. |
| `redis` | an action writes a Redis model | `RedisAdapter \| Promise<RedisAdapter>` | The connection the actions' queued Redis writes are made over. `db.close()` does not close it. |
| `strictShards` | a model has `@@shard(key: …)` | `boolean` | Refuse, instead of warn about, a query on a sharded model that does not pin its key. |
| `standbys` | the `cluster` block has a standby with a `url` | `{ NAME?: Adapter \| Promise<Adapter> }` | A connection per standby, by the schema's standby names. One left out is not read from. |
| `reader` | the `cluster` block has `reader` | `Adapter \| Promise<Adapter>` | A connection to the read endpoint, read from like a standby. |

**Returns** a [`UnifiedDb`](#the-unifieddb-class).

**Errors**

- The tenant has no schema: `tenant acme has no schema; create it with udb push --tenant acme`.
- The first adapter is a standby, or a standby adapter is not one (checked with `pg_is_in_recovery()`), or a standby name is not one of the schema's: `Invalid`. Every connection the call opened is closed first.
- The generated file's schema model version is not one the runtime reads: a plain `Error` that names both versions and `udb generate --upgrade-runtime`.

If connecting fails, the adapter's connection is closed before the error is thrown.

**SQL sent:** `SELECT oid::text, typelem::text, typcategory::text, typname::text FROM pg_type WHERE oid = ANY($1::oid[])` for the schema's types; with `tenant`, `SELECT (to_regnamespace($1) IS NOT NULL)::text` and `SELECT set_config('search_path', $1, false)`; with standbys, `SELECT pg_is_in_recovery()::text` on each connection.

::tabs client

::tab TypeScript

```ts
import { nodePostgres } from "./adapters/node-postgres.ts";
import { createClient } from "./unified_db_store.ts";

const db = await createClient(nodePostgres(process.env.STORE_DATABASE_URL!));
try {
  // …
} finally {
  db.close();
}
```

::tab Go

```go
conn, err := sql.Open("pgx", os.Getenv("STORE_DATABASE_URL"))
if err != nil {
	log.Fatal(err)
}
defer conn.Close()
db := store.New(conn)
```

::end-tabs

### `createClient()` (Redis)

Opens the client of one Redis datasource. Exported by `unified_db_tasks.ts`.

```ts
export async function createClient(adapter: kv.RedisAdapter | Promise<kv.RedisAdapter>): Promise<UnifiedDb>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `adapter` | `RedisAdapter \| Promise<RedisAdapter>` | From `nodeRedis`. |

**Returns** the Redis [`UnifiedDb`](#redis-client): one [store](#redis-store-methods) per model, `redis` (the adapter), `lib` (the function library's name, here `"udb_tasks"`) and `close()`. Nothing is sent until the first call.

::tabs client

::tab TypeScript

```ts
import { createClient as redis } from "redis";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db_tasks.ts";

const tasks = await createClient(nodeRedis(await redis({ url: process.env.TASKS_REDIS_URL! }).connect()));
```

::tab Go

```go
db := cache.New(conn) // conn implements cache.Redis over the program's own driver
```

::end-tabs

### `createClient()` (several datasources)

Opens the clients of every datasource the generator holds. Exported by `unified_db.ts` when the generator holds more than one.

```ts
export async function createClient(adapters: {
  "store": Parameters<typeof open_store>[0];
  "identity": Parameters<typeof open_identity>[0];
  "tasks": Parameters<typeof open_tasks>[0];
}): Promise<{ store: store.UnifiedDb; identity: identity.UnifiedDb; tasks: tasks.UnifiedDb; close(): void }>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `adapters` | object | One adapter per datasource, keyed by the schema's datasource names. |

**Returns** one client per datasource under the same names, and `close()`, which closes all of them. When a PostgreSQL datasource has actions that write a Redis datasource the same generator holds, its client is given that datasource's adapter as its `redis` option (here `store` gets `tasks`).

They are separate databases: no transaction spans two of them. Go has no counterpart: a Go package holds one datasource.

```ts
import { createClient } from "./unified_db.ts";

const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(process.env.IDENTITY_DATABASE_URL!),
  store: nodePostgres(process.env.STORE_DATABASE_URL!),
  tasks: nodeRedis(await redis({ url: process.env.TASKS_REDIS_URL! }).connect()),
});
```

## The `UnifiedDb` class

The PostgreSQL client. One member per model, named after the model with a lower-case first letter (`db.orderItem`), each a [`Delegate`](#model-queries). A mirrored model is a `Mirror`: `findMany`, `findFirst`, `findUnique`, `count`, `aggregate` and `groupBy` only.

```ts
export class UnifiedDb {
  readonly orm: rt.Orm;
  readonly customer: rt.Delegate<CustomerTypes>;
  readonly product: rt.Delegate<ProductTypes>;
  // … one per model
  transaction<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T>;
  read<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T>;
  as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>, options: { read?: boolean } = {}): Promise<T>;
  close(): void;
}
```

A model whose member name would be `orm`, `redis`, `transaction`, `read`, `close`, `connect`, `constructor`, `fn`, `action` (or `cluster`, with a cluster block) is refused by `udb generate`: rename the model.

### `transaction()`

Runs a callback in one read-write transaction.

```ts
transaction<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `work` | `(tx: UnifiedDb) => Promise<T>` | Runs inside the transaction. Use `tx`, not the outer client. |

**Returns** what `work` resolves to. The transaction commits if `work` resolves and rolls back if it throws.

**Errors**

- `Conflict`: a serialization failure or deadlock (SQLSTATE `40001`, `40P01`). It is not retried; retry in a new transaction.
- `CommitUnknown`: the connection failed while the commit was sent. `error.requestId` holds the id the commit was sent with. It is never retried.

**SQL sent:** `BEGIN ISOLATION LEVEL REPEATABLE READ`, the callback's statements, then `COMMIT` or `ROLLBACK`.

- A client is one connection that runs one operation at a time; calls started together queue. A call on the outer `db` from inside the callback waits for the transaction to end, so it never finishes.
- `tx.transaction(…)` runs its callback in the same transaction. There is no savepoint.
- Outside `transaction`, every write method runs in a transaction of its own. A read without `include` is one statement and no transaction.

::tabs client

::tab TypeScript

```ts
await db.transaction(async (tx) => {
  await tx.product.update({ where: { id: 1 }, data: { price: 1 } });
  throw new Error("changed my mind"); // rolls back
});
```

::tab Go

```go
err := db.Tx(ctx, func(tx *store.DB) error {
	if _, err := tx.Product.Update(ctx, store.ProductCols.Id.Eq(1), store.ProductCols.Price.Set(1)); err != nil {
		return err
	}
	return errors.New("changed my mind") // rolls back
})
```

::end-tabs

### `read()`

Runs a callback in one transaction that only reads, against one snapshot.

```ts
read<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `work` | `(tx: UnifiedDb) => Promise<T>` | Runs inside the transaction. |

**Returns** what `work` resolves to. The transaction is rolled back at the end: there is nothing to commit.

**Errors**

- Any write, procedure or action through `tx`: `Invalid`, `this transaction only reads: a write, a procedure or an action is refused before anything is sent`.
- A raw statement or a function that writes: refused by the server, SQLSTATE `25006` (`Validation`).
- A `@@storage(MemoryOnly)` model while the transaction is on a standby, which does not have its table: `Invalid`.

**SQL sent:** `BEGIN ISOLATION LEVEL REPEATABLE READ`, `SET TRANSACTION READ ONLY`, the reads, `ROLLBACK`.

With standbys it runs on one of them, chosen as a single read's is; with none usable, on the primary. A standby that fails part-way is not retried on the primary: `work` would run twice. Inside a transaction, `tx.read(…)` runs its callback in the same transaction through a client that refuses writes.

::tabs client

::tab TypeScript

```ts
const orders = await db.read((tx) => tx.order.findMany({ orderBy: { id: "asc" } }));
```

::tab Go

```go
err := db.Read(ctx, func(tx *store.DB) error {
	_, err := tx.Order.FindMany(ctx, store.Query{})
	return err
})
```

::end-tabs

### `as()`

Runs a callback in one transaction as an auth identity, so the schema's [access rules](/docs/language/access) decide what it sees and changes. Generated when the schema declares roles.

```ts
as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>, options: { read?: boolean } = {}): Promise<T>;

// examples/store declares `auth from Customer`, so Auth is only the key of that row:
export type Auth = { userId: rt.IntInput };

// A schema with `auth { userId Int }` and roles reader, editor would give instead:
// export type Auth = { role: "reader" | "editor"; userId: rt.IntInput };
```

| Parameter | Type | Description |
| --- | --- | --- |
| `auth` | `Auth` | With `auth from Model`: the key of the row the request runs as. With `auth { … }`: `role` and the auth values. Values are a `string`, `number`, `bigint`, `boolean` or `Date`; one that is `null` or left out stays unset. |
| `work` | `(tx: UnifiedDb) => Promise<T>` | Runs inside the transaction. |
| `options.read` | `boolean` | Run the transaction as [`read`](#read) does: read-only, on a standby when one is usable. |

**Returns** what `work` resolves to.

**Errors**

- No row for the key (with `auth from Model`): `Invalid`, ``no `Customer` has id 99``.
- A role the schema does not declare, a name that is not an auth value, or a missing key: `Invalid`, thrown when `as` is called, before a promise is returned.
- Called inside a transaction: ``call `as` on the client, not inside a transaction``.
- With `rules "client"` or `"both"`: a denied operation is `Validation` with `permission denied: …`; a call the client cannot check is refused with ``permission denied: … is not checked by the client; run it outside `as` `` (`queryRaw`, `readRaw`, `executeRaw`, functions, procedures, actions, `traverse`, `reach`, `search`, `patchJson`).

**SQL sent:** `BEGIN ISOLATION LEVEL REPEATABLE READ`; with `auth from Model`, a `SELECT` of the row as the program's own login; then `SET LOCAL ROLE "role"` (not with `rules "client"`) and one `SELECT set_config('udb.NAME', $1, true), …` for the auth values (with a `@@shard` model in the schema, one `SET LOCAL udb.NAME = '…'` each instead, which Citus carries to its worker nodes: see [access rules](/docs/language/access#how-rules-are-enforced)); the callback's statements; `COMMIT` or `ROLLBACK`. The role and the values end with the transaction. With `{ read: true }` and `auth from Model`, the row is read on the primary first, in a transaction of its own.

::tabs client

::tab TypeScript

```ts
const asAnn = { userId: 1 };
const orders = await db.as(asAnn, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }));
await db.as(asAnn, (tx) => tx.order.create({ data: { id: 101, customerId: 1 } }));
const seen = await db.as(asAnn, (tx) => tx.order.findMany(), { read: true });
```

::tab Go

```go
asAnn := store.Auth{UserId: 1}
err := db.As(ctx, asAnn, func(tx *store.DB) error {
	_, err := tx.Order.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.OrderCols.Id.Asc()}})
	return err
})
err = db.AsRead(ctx, asAnn, func(tx *store.DB) error {
	_, err := tx.Order.FindMany(ctx, store.Query{})
	return err
})
```

::end-tabs

### `shard()`

The same client limited to one shard key value. Generated when a model has `@@shard(key: …)`; `examples/store` has none.

```ts
shard(value: KeyType): UnifiedDb; // KeyType: the union of the shard key fields' types
```

Every read and write of a `@@shard(key: …)` model gets `key = value`, and a create fills the key; a key that names another value is `Invalid`. Reference and unsharded models are unchanged. Inside a transaction, call `shard` on `tx`.

Without `shard`, a query on a sharded model that does not pin its key (to a value, an `equals`, or an `in` list) runs on every node. The client warns once per model with `console.warn`, or refuses the query with `strictShards: true`.

::tabs client

::tab TypeScript

```ts
const acme = db.shard(42);
await acme.order.findMany();
```

::tab Go

```go
acme := db.Shard(42)
_, err := acme.Order.FindMany(ctx, store.Query{})
```

::end-tabs

### `cluster.status()`

The cluster as the server reports it. Generated when the datasource has a `cluster` block; `examples/store` has none.

```ts
readonly cluster: { status: () => Promise<rt.ClusterStatus> };
```

**Returns** a `ClusterStatus`: the server's role and position, its standbys, slots, declared settings, publications, subscriptions and every difference from the schema's `cluster` block (`drift`). Without `pg_monitor` the role sees only its own sessions; the result then has `visible: false` and reports no standby as missing. No address is in it.

**SQL sent:** one read-only statement, the one `udb stats` and `udb cluster check` send, run on this connection as its role.

::tabs client

::tab TypeScript

```ts
const status = await db.cluster.status();
status.drift; // [] when the server matches the schema
```

::tab Go

```go
status, err := db.Cluster(ctx)
```

::end-tabs

### `close()`

Closes the adapter's connection, and the standbys' connections.

```ts
close(): void;
```

It does not close the `redis` adapter given to `createClient`. A Go client holds no connection of its own: close the `*sql.DB`.

### `fn` and `action` (deprecated)

Positional forms of the [routine exports](#routines), kept for older code.

```ts
readonly fn: {
  objectId: () => Promise<string | null>;
  orderTotal: (orderId: rt.IntInput) => Promise<bigint | null>;
  restock: (productId: rt.IntInput, amount: rt.IntInput) => Promise<void>;
  payOrder: (orderId: rt.IntInput) => Promise<void>;
};
readonly action: {
  signIn: (customerId: rt.IntInput, token: string) => Promise<Customer | null>;
  signOut: (token: string) => Promise<void>;
  ordersOf: (customerId: rt.IntInput) => Promise<Order[]>;
};
```

Each takes the routine's arguments in order and calls the export. Both are marked `@deprecated`.

## Model queries

Every model accessor is a `Delegate<T>`. `T` bundles the model's generated types: for `Product`, the row `Product`, `ProductWhere`, `ProductUnique`, `ProductCreate`, `ProductUpdate`, `ProductInclude`, the union of its scalar field names and its traversal fields.

Every method checks its arguments before anything is sent. An unknown option, field or operator is an `Invalid` error, not ignored.

The statements below are the shapes the runtime builds; identifiers are always quoted and values are always parameters (`$1`, `$2`, …).

### `findMany()`

The rows that match a condition.

```ts
findMany(args?: FindArgs<T>): Promise<T["model"][]>;

interface FindArgs<T> {
  where?: T["where"];
  orderBy?: OrderBy<T["field"]>; // { field: "asc" | "desc" } or a list of them
  take?: number;
  skip?: number;
  cursor?: T["unique"];
  include?: T["include"];
}
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["where"]` | A [condition](#conditions-where). Without it, every row. |
| `orderBy` | `OrderBy` | `{ field: "asc" \| "desc" }` or a list of them; scalar fields only. The primary key is appended as the last terms. Without it, primary key order. |
| `take` | `number` | At most this many rows. A non-negative integer. |
| `skip` | `number` | Skip this many rows first. A non-negative integer. |
| `cursor` | `T["unique"]` | Primary-key values to start at, inclusive. Needs ordering by the primary key in one direction (or no `orderBy`). The type allows any unique key; the runtime refuses one that is not the primary key. |
| `include` | `T["include"]` | Relations to load: see [include](#include). |

**Returns** `T["model"][]`. Relation fields are present only when included.

**Errors** `Invalid` for a wrong argument; `Validation` and the other database codes for a refusal of the server (a role that may not read a column, for instance).

**SQL sent:** one `SELECT … FROM "public"."products" AS t0 WHERE … ORDER BY … LIMIT … OFFSET …`. Each included relation is a correlated subquery in the same statement, so the whole tree is one snapshot. The runtime falls back to one statement per relation level, inside one transaction, when a level has more than 100 columns and nested includes together, or holds a `File` column.

::tabs client

::tab TypeScript

```ts
const stock = await db.product.findMany({
  where: { id: { in: [1, 3] } },
  orderBy: { id: "asc" },
});
const page = await db.product.findMany({ cursor: { id: 3 }, orderBy: { id: "asc" }, take: 2 });
```

::tab Go

```go
stock, err := db.Product.FindMany(ctx, store.Query{
	Where:   store.ProductCols.Id.In(1, 3),
	OrderBy: []store.OrderBy{store.ProductCols.Id.Asc()},
})
```

::end-tabs

### `findFirst()`

The first row that matches, or `null`.

```ts
findFirst(args?: FindArgs<T>): Promise<T["model"] | null>;
```

Takes the same options as [`findMany`](#findmany) and runs it with `take: 1`.

**Returns** the row, or `null` when nothing matches.

::tabs client

::tab TypeScript

```ts
const cheapest = await db.product.findFirst({ orderBy: { price: "asc" } });
```

::tab Go

```go
cheapest, err := db.Product.FindFirst(ctx, store.Query{OrderBy: []store.OrderBy{store.ProductCols.Price.Asc()}})
```

::end-tabs

### `findUnique()`

One row by its primary key or one declared unique set.

```ts
findUnique(args: { where: T["unique"]; include?: T["include"] }): Promise<T["model"] | null>;

export type ProductUnique = { id: rt.IntInput } | { sku: string };
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["unique"]` | Exactly the primary key or one unique set (`@unique`, `@@unique`, a unique index). |
| `include` | `T["include"]` | Relations to load. |

**Returns** the row, or `null` when there is no such row.

**Errors** `Invalid` when `where` names anything other than one unique set.

**SQL sent:** one `SELECT … WHERE "id" = $1` (with the include subqueries).

Go has no lookup by key of its own: use `FindFirst` with a condition on the key.

```ts
const bolt = await db.product.findUnique({ where: { sku: "B-M6" } });
const ann = await db.customer.findUnique({
  where: { id: 1 },
  include: { orders: { include: { items: true } } },
});
```

### `count()`

How many rows match.

```ts
count(args?: { where?: T["where"] }): Promise<number>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["where"]` | A condition. Without it, every row. |

**Returns** a `number`.

**SQL sent:** `SELECT count(*) …` with the condition.

::tabs client

::tab TypeScript

```ts
const products = await db.product.count();
const reviews = await db.review.count({ where: { product: { is: { name: "Claw hammer" } } } });
```

::tab Go

```go
products, err := db.Product.Count(ctx, store.Cond{})
reviews, err := db.Review.Count(ctx, store.WhereReviewProduct(store.ProductCols.Name.Eq("Claw hammer")))
```

::end-tabs

### `aggregate()`

One row of aggregates over the rows that match.

```ts
aggregate(args: AggregateArgs<T>): Promise<AggregateResult>;

interface AggregateArgs<T> {
  where?: T["where"];
  count?: boolean;
  sum?: T["field"][];
  avg?: T["field"][];
  min?: T["field"][];
  max?: T["field"][];
}
interface AggregateResult {
  count?: number;
  sum?: Record<string, unknown>;
  avg?: Record<string, unknown>;
  min?: Record<string, unknown>;
  max?: Record<string, unknown>;
}
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["where"]` | A condition. |
| `count` | `boolean` | Count the rows. |
| `sum`, `avg`, `min`, `max` | field names | The fields to aggregate. |

**Returns** an `AggregateResult` with the parts asked for. `count` is a `number`; the sum of an `Int` field is a `bigint`.

**Errors** `Invalid` when nothing is asked for.

**SQL sent:** one `SELECT COUNT(*) AS "a0", MAX(t0."price") AS "a1", … FROM "public"."products" AS t0 WHERE …`.

Go has no aggregates other than `Count`.

```ts
const totals = await db.product.aggregate({ where: { categoryId: 2 }, count: true, sum: ["stock"], max: ["price"] });
```

### `groupBy()`

Aggregates per distinct combination of fields.

```ts
groupBy(args: AggregateArgs<T> & { by: T["field"][] }): Promise<(AggregateResult & { by: Record<string, unknown> })[]>;
```

| Option | Type | Description |
| --- | --- | --- |
| `by` | field names | The fields to group by. |
| others | | As [`aggregate`](#aggregate). |

**Returns** one result per group, ordered by the `by` fields, each with the group's values in `by`.

**Errors** `Invalid` when nothing is asked for. There is no `HAVING`.

**SQL sent:** one `SELECT t0."category_id" AS "g0", COUNT(*) AS "a0", … FROM … AS t0 WHERE … GROUP BY t0."category_id" ORDER BY t0."category_id"`.

```ts
const perCategory = await db.product.groupBy({ by: ["categoryId"], count: true, sum: ["stock"] });
```

## Model writes

Every write outside [`transaction`](#transaction) runs in a transaction of its own, and every write of a mirrored model is refused.

### `create()`

Inserts one row and everything nested in `data`.

```ts
create(args: { data: T["create"]; include?: T["include"] }): Promise<T["model"]>;
```

| Option | Type | Description |
| --- | --- | --- |
| `data` | `T["create"]` | The row. Relation fields take [nested writes](#nested-writes). |
| `include` | `T["include"]` | Relations to load in the returned row. |

`ProductCreate` lists every scalar field. A field is optional when it is nullable, has a default, or is the foreign key of a relation the data can set. Fields the data leaves out are [filled](#defaults) by the client or the database.

**Returns** the row as stored, read back after the insert, so trigger changes show.

**Errors**

- A required field left out: `Invalid`, `` `Product.name` is required ``.
- `Constraint`: a unique, foreign key, not-null or check violation (SQLSTATE class `23`).
- `NotFound`: a nested `connect` names a row that does not exist.
- `Validation`: any other refusal, including a trigger's `raise`.

**SQL sent:** `BEGIN ISOLATION LEVEL REPEATABLE READ`; `INSERT INTO "public"."products" (…) VALUES ($1, …) RETURNING *`, one per nested row; a `SELECT` of the row with its includes; `COMMIT`.

::tabs client

::tab TypeScript

```ts
await db.order.create({ data: { id: 100, customerId: 1 } });
await db.category.create({
  data: { id: 1, name: "Hardware", children: { create: [{ id: 2, name: "Fasteners" }] } },
  include: { children: true },
});
```

::tab Go

```go
order, err := db.Order.Create(ctx, store.OrderCreate{Id: 100, CustomerId: 1})
```

::end-tabs

### `createMany()`

Inserts several rows in one transaction.

```ts
createMany(args: { data: T["create"][] }): Promise<number>;
```

| Option | Type | Description |
| --- | --- | --- |
| `data` | `T["create"][]` | The rows. |

**Returns** how many rows were inserted.

**Errors** as [`create`](#create). One failure rolls back every row.

**SQL sent:** one `INSERT` per record, in one transaction.

```ts
await db.category.createMany({
  data: [{ id: 2, name: "Fasteners", parentId: 1 }, { id: 3, name: "Tools", parentId: 1 }],
});
```

### `update()`

Changes the row a unique key names.

```ts
update(args: { where: T["unique"]; data: T["update"]; include?: T["include"] }): Promise<T["model"]>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["unique"]` | The primary key or a unique set. |
| `data` | `T["update"]` | Every scalar field except the primary key, all optional, plus nested writes. `undefined` entries are ignored. |
| `include` | `T["include"]` | Relations to load in the returned row. |

**Returns** the row after the change.

**Errors** `NotFound` when there is no such row; `Constraint`, `Validation` from the server.

**SQL sent:** in one transaction, `UPDATE "public"."products" SET "price" = $1 WHERE "id" = $2`, then a `SELECT` of the row.

::tabs client

::tab TypeScript

```ts
const bolt = await db.product.update({ where: { id: 1 }, data: { price: 30 } });
```

::tab Go

```go
changed, err := db.Product.Update(ctx, store.ProductCols.Id.Eq(1), store.ProductCols.Price.Set(30))
```

::end-tabs

Go's `Update` takes any condition and returns every row it changed.

### `updateMany()`

Changes scalar fields of every row that matches.

```ts
updateMany(args: { where?: T["where"]; data: T["update"] }): Promise<number>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["where"]` | A condition. Without it, every row. |
| `data` | `T["update"]` | Scalar fields only. |

**Returns** how many rows changed.

**Errors** `Invalid` for a nested write: `updateMany changes scalar fields only`.

**SQL sent:** `UPDATE … SET … WHERE …`. With a relation condition, the matching primary keys are read first and the rows are written by key in groups of 32.

```ts
await db.order.updateMany({ where: { status: "pending", customerId: 1 }, data: { status: "cancelled" } });
```

### `upsert()`

Updates the row a unique key names, or creates it.

```ts
upsert(args: { where: T["unique"]; create: T["create"]; update: T["update"]; include?: T["include"] }): Promise<T["model"]>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["unique"]` | The row to look for. |
| `create` | `T["create"]` | The row to insert when there is none. |
| `update` | `T["update"]` | The change to make when there is one. |
| `include` | `T["include"]` | Relations to load in the returned row. |

**Returns** the row as stored.

**SQL sent:** in one transaction, a `SELECT` by the key, then an `INSERT` or an `UPDATE`, then a `SELECT` of the row. It is not `INSERT … ON CONFLICT`: two upserts racing for a new key can both try to insert, and one of them fails.

Go has no upsert.

```ts
const bolt = await db.product.upsert({
  where: { sku: "B-M6" },
  create: { id: 1, categoryId: 2, sku: "B-M6", name: "Steel bolt M6", description: "Hex bolt.", price: 25, stock: 100, specs: { weightG: 12 } },
  update: { stock: 100 },
});
```

### `delete()`

Deletes the row a unique key names and returns it.

```ts
delete(args: { where: T["unique"]; include?: T["include"] }): Promise<T["model"]>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["unique"]` | The primary key or a unique set. |
| `include` | `T["include"]` | Relations to load in the returned row, as they were. |

**Returns** the row as it was.

**Errors** `NotFound` when there is no such row; `Constraint` when a foreign key restricts the delete.

**SQL sent:** in one transaction, a `SELECT` of the row, then `DELETE FROM … WHERE` its primary key.

::tabs client

::tab TypeScript

```ts
const gone = await db.review.delete({ where: { id: 1 } });
```

::tab Go

```go
removed, err := db.Review.Delete(ctx, store.ReviewCols.Id.Eq(1)) // how many
```

::end-tabs

### `deleteMany()`

Deletes every row that matches.

```ts
deleteMany(args?: { where?: T["where"] }): Promise<number>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `T["where"]` | A condition. Without it, every row. |

**Returns** how many rows were deleted.

**SQL sent:** `DELETE FROM … WHERE …`. With a relation condition, the matching primary keys are read first and the rows are deleted by key in groups of 32.

```ts
await db.stockEvent.deleteMany();
await db.order.deleteMany({ where: { status: "cancelled" } });
```

## Search, vectors and JSON

### `search()`

Full-text matches in one of the model's `@@search` indexes, best first.

```ts
search(index: string, text: string, limit: number): Promise<{ record: T["model"]; score: number }[]>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `index` | `string` | The name of one of the model's `@@search` indexes. |
| `text` | `string` | PostgreSQL web search syntax: words, `"phrases"`, `or`, `-word`. |
| `limit` | `number` | At most this many matches. |

**Returns** the matches with their `ts_rank` score.

**Errors** `Invalid` for an unknown index; refused inside `as` when the client checks the rules.

**SQL sent:**

```sql
SELECT ts_rank('{…weights…}', (document), q)::float8 AS "__score", t.*
FROM "public"."products" t, websearch_to_tsquery('english', $1) q
WHERE (document) @@ q
ORDER BY 1 DESC, "id" LIMIT $2
```

::tabs client

::tab TypeScript

```ts
const hits = await db.product.search("product_text", "hammer or bolt", 5);
hits.map((hit) => hit.record.name);
```

::tab Go

```go
hits, err := db.Product.Search(ctx, "product_text", "hammer or bolt", 5)
```

::end-tabs

### `nearest()`

The rows whose `Vector` field is nearest to a vector, nearest first. Needs the pgvector extension.

```ts
nearest(
  field: T["field"],
  vector: number[],
  args: { limit: number; metric?: "cosine" | "l2" | "ip"; where?: T["where"] },
): Promise<{ record: T["model"]; distance: number }[]>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `field` | field name | A `Vector` field. |
| `vector` | `number[]` | As many finite numbers as the field's dimension. |
| `args.limit` | `number` | At most this many rows. |
| `args.metric` | `"cosine" \| "l2" \| "ip"` | Default `"cosine"`. `"ip"` is the negative inner product, as pgvector defines it. |
| `args.where` | `T["where"]` | A further condition. |

**Returns** the rows with their distance. Rows without a vector are never returned.

**SQL sent:** `SELECT ("embedding" <=> $1::vector) AS "__distance", t0.* FROM … AS t0 WHERE "embedding" IS NOT NULL AND … ORDER BY "__distance" LIMIT …` (`<->` for `l2`, `<#>` for `ip`).

::tabs client

::tab TypeScript

```ts
const near = await db.product.nearest("embedding", [1, 0, 0], { limit: 2 });
```

::tab Go

```go
near, err := db.Product.Nearest(ctx, store.ProductCols.Embedding, store.Vector{1, 0, 0}, store.Cosine, 2, store.Cond{})
```

::end-tabs

### `patchJson()`

Replaces, or removes, the value at a path inside a JSON field of one row.

```ts
patchJson(where: T["unique"], field: T["field"], path: string, replacement?: unknown): Promise<void>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `where` | `T["unique"]` | The row. |
| `field` | field name | A `Json` field or a field of a declared `type`. |
| `path` | `string` | Starts with `$` and uses `.member` and `[index]` steps. |
| `replacement` | any JSON value | The new value. Without it, the value at the path is removed. |

**Errors** `NotFound` when there is no such row; refused inside `as` when the client checks the rules.

**SQL sent:** `UPDATE … SET "specs" = jsonb_set("specs", $1::text[], $2::jsonb, true) WHERE …`, or `"specs" #- $1::text[]` to remove. Sibling paths are untouched.

Go has no counterpart.

```ts
await db.product.patchJson({ id: 1 }, "specs", "$.color", "black");
await db.product.patchJson({ id: 1 }, "specs", "$.color"); // removes it
```

## Graph

### `reach.FIELD()`

The records within a number of steps of a record, over a traversal field. One function per traversal field of the model, typed by the model it reaches.

```ts
readonly reach: { [field]: (start: unknown[], args: { hops: number }) => Promise<Target[]> };
```

For `examples/store`: `customer.reach.following`, `customer.reach.followers`, `customer.reach.wishlist`, `product.reach.wishedBy`, `product.reach.addOns`, `product.reach.addOnFor`, `product.reach.suppliers`, `supplier.reach.supplies`.

| Parameter | Type | Description |
| --- | --- | --- |
| `start` | `unknown[]` | The primary key values of the start record. |
| `args.hops` | `number` | Steps to walk: 0 to 8 when both ends of the edge are one model, 0 or 1 between two models. |

**Returns** every record within `hops` steps, nearest first, without the start record when both ends of the edge are one model.

**Errors** `ResourceLimit` above 8 hops; `Invalid` for more than 1 hop between two models; refused inside `as` when the client checks the rules.

**SQL sent:** one recursive statement:

```sql
WITH RECURSIVE reach(k0, depth) AS (
  SELECT e."followee", 1 FROM "public"."follows" e WHERE (e."follower") = ($1) AND $2 >= 1
  UNION SELECT e."followee", r.depth + 1 FROM "public"."follows" e JOIN reach r ON (e."follower") = (r.k0) WHERE r.depth < $2)
SELECT t.* FROM "public"."customers" t
JOIN (SELECT k0, min(depth) AS depth FROM reach GROUP BY k0) r ON (t."id") = (r.k0)
WHERE (r.k0) <> ($1) ORDER BY r.depth, t."id"
```

::tabs client

::tab TypeScript

```ts
const followed = await db.customer.reach.following([1], { hops: 2 }); // Customer[]
const wishlist = await db.customer.reach.wishlist([1], { hops: 1 });  // Product[]
```

::tab Go

```go
followed, err := db.ReachCustomerFollowing(ctx, 1, 2) // []store.Customer
wishlist, err := db.ReachCustomerWishlist(ctx, 1, 1)  // []store.Product
```

::end-tabs

### `traverse()`

On an edge model: the records reachable over the edge. Its result type is the type argument you give it.

```ts
traverse<R = unknown>(start: unknown[], args: { hops: number; inbound?: boolean }): Promise<R[]>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `start` | `unknown[]` | The primary key values of the start record. |
| `args.hops` | `number` | As for `reach`. |
| `args.inbound` | `boolean` | Walk from the edge's `to` model to its `from` model. Default: from `from` to `to`. |

**Returns** records of the edge's `to` model, or of its `from` model when `inbound`.

**Errors** `Invalid` on a model that is not an edge; otherwise as `reach`.

Go has no counterpart: use the `Reach…` methods.

```ts
const followed = await db.follows.traverse<Customer>([1], { hops: 1 });
const followers = await db.follows.traverse<Customer>([2], { hops: 1, inbound: true });
```

## Routines

Each `function`, `procedure` and action of the schema is a named export of the generated module of the datasource that runs it. The client is the first argument and the arguments are passed by name; a routine without parameters takes the client alone. Arguments are encoded as the schema types them and sent as parameters.

`udb generate` refuses a routine named like a JavaScript reserved word or like a name the module holds itself (`SCHEMA`, `UnifiedDb`, `createClient`, `connect`, `rt`, `REDIS_MODELS`), and a parameter named like a reserved word.

### Functions

A `function` of the schema. On a datasource that routes reads, one proven to only read may run on a standby.

```ts
export async function objectId(db: UnifiedDb): Promise<string | null>;
export async function orderTotal(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<bigint | null>;
```

**Returns** the function's result, `null` when it returns null.

**Errors** `Validation` for a `raise`; refused inside `as` when the client checks the rules.

**SQL sent:** `SELECT "public"."orderTotal"($1)`.

::tabs client

::tab TypeScript

```ts
import { orderTotal } from "./unified_db_store.ts";
const total = await orderTotal(db, { orderId: 100 }); // bigint | null
```

::tab Go

```go
total, err := db.OrderTotal(ctx, 100) // *int64
```

::end-tabs

### Procedures

A `procedure` of the schema.

```ts
export async function restock(db: UnifiedDb, args: { productId: rt.IntInput; amount: rt.IntInput }): Promise<void>;
export async function payOrder(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<void>;
```

**Errors** `Validation` for a `raise` (the server's message, with the SQLSTATE appended); refused by `read`; refused inside `as` when the client checks the rules.

**SQL sent:** `CALL "public"."restock"($1, $2)`. Always on the primary.

::tabs client

::tab TypeScript

```ts
import { payOrder, restock } from "./unified_db_store.ts";
await restock(db, { productId: 1, amount: 50 });
await db.transaction((tx) => payOrder(tx, { orderId: 100 }));
```

::tab Go

```go
err := db.Restock(ctx, 1, 50)
err = db.Tx(ctx, func(tx *store.DB) error { return tx.PayOrder(ctx, 100) })
```

::end-tabs

### Actions

An action of the schema. It runs in one PostgreSQL transaction.

```ts
export async function ordersOf(db: UnifiedDb, args: { customerId: rt.IntInput }): Promise<Order[]>;
export async function signIn(db: UnifiedDb, args: { customerId: rt.IntInput; token: string }): Promise<Customer | null>;
export async function signOut(db: UnifiedDb, args: { token: string }): Promise<void>;
```

| Action result | Return type |
| --- | --- |
| none | `Promise<void>` |
| a value | `Promise<T \| null>` |
| one row | `Promise<Model \| null>` |
| rows | `Promise<Model[]>` |

**SQL sent:** `SELECT "public"."ordersOf"($1)::text`. The result comes back as JSON text and is decoded by the model's types.

An action that writes a Redis model (`signIn`, `signOut` here) does not write Redis inside its transaction: each write is a row of the outbox table, committed with everything else, and made once the transaction commits (see [the outbox](/docs/language/outbox)). For such an action:

- The client must have been given `redis`; otherwise `Configuration`: ``action `signIn` writes redis: pass `redis` to createClient``.
- It cannot run inside `transaction` or `as` (`Invalid`).
- An action that raises writes nothing: PostgreSQL rolls back and nothing is queued.
- A queued write that cannot be made throws `Transport` with ``postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain``. Nothing is lost; [`drain`](#ormdrain) makes it later.

An action that writes no Redis model has none of these limits and may run inside `transaction`.

::tabs client

::tab TypeScript

```ts
import { ordersOf, signIn, signOut } from "./unified_db_store.ts";
const orders = await ordersOf(store, { customerId: 1 });
const customer = await signIn(store, { customerId: 900, token: "t-zed-2" }); // Customer | null
await signOut(store, { token: "t-zed-2" });
```

::tab Go

```go
orders, err := db.OrdersOf(ctx, 1)
customer, err := db.SignIn(ctx, redis, 900, "t-zed-2") // *store.Customer
err = db.SignOut(ctx, redis, "t-zed-2")
```

::end-tabs

### `orm.drain()`

Makes the Redis writes that committed actions queued.

```ts
drain(): Promise<{ made: number; failed: number; stuck?: string }>;
```

**Returns** how many writes were made and how many failed; `stuck` is the first failure's message.

**Errors** `Configuration` when the client has no `redis`. Call it on the client, not inside a transaction.

**SQL sent:** per batch of 100, in one transaction: `SET LOCAL lock_timeout = '5s'`, `SELECT pg_advisory_xact_lock(hashtext('_udb_outbox'))`, `SELECT "id"::text, "v"::text, "op"::text FROM "public"."_udb_outbox" WHERE ("v", "id"::text) > ($1, $2) ORDER BY "v", "id"::text LIMIT 100`; for each write made, `DELETE` of it and of older writes of the same Redis row; for each that fails, `UPDATE … SET "attempts" = "attempts" + 1, "error" = $2`. Each write is one `FCALL udb_SOURCE_apply` on Redis.

Writes are made in the order of their versions. One drain runs at a time for a database; another waits for it up to five seconds. A write that fails stays queued with its error.

::tabs client

::tab TypeScript

```ts
const { made, failed, stuck } = await store.orm.drain();
```

::tab Go

```go
made, err := db.Drain(ctx, redis)
```

::end-tabs

## The `Orm` class

`db.orm` offers every model operation by model name, for code that has no generated types, and runs raw SQL. The model operations take the same argument objects as the typed methods, with [`select`](#select) in addition:

```ts
await db.orm.findMany("Customer", { select: { name: true }, orderBy: { id: "asc" } });
await db.orm.reach("Customer", "following", [1], { hops: 1 });
```

### `orm.queryRaw()`

Runs one statement and returns its rows.

```ts
queryRaw(sql: string, params: Value[] = []): Promise<{ columns: string[]; rows: unknown[][] }>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `sql` | `string` | One statement with `$1`, `$2`, … placeholders. |
| `params` | `Value[]` | Wire values, built with `rt.encode(type, value)`. |

**Returns** the column names and the rows, values decoded as the model API decodes them. No transaction of its own; always on the primary. Refused inside `as` when the client checks the rules.

```ts
import * as rt from "./runtime/orm.ts";
const { rows } = await db.orm.queryRaw('SELECT "name" FROM "public"."products" WHERE "price" > $1', [rt.encode("Int", 100)]);
```

### `orm.readRaw()`

Runs one statement in a transaction that is then discarded.

```ts
readRaw(sql: string, params: Value[] = []): Promise<{ columns: string[]; rows: unknown[][] }>;
```

As `queryRaw`, but routed to a standby when the client has one, and a write in it changes nothing.

### `orm.executeRaw()`

Runs one statement in a transaction that commits.

```ts
executeRaw(sql: string, params: Value[] = []): Promise<number>;
```

**Returns** the affected row count. Always on the primary.

### `orm.routed`

Where the last read that could be routed went.

```ts
type Route = {
  target: "primary" | "standby";
  standby?: string;
  pinned?: "after-write" | "lag" | "standby-error" | "no-standbys";
};
```

`pinned` says why a read stayed on the primary: no standby shows this client's last write yet (`after-write`), none is within its lag bound (`lag`), a standby failed (`standby-error`), or the client has none.

::tabs client

::tab TypeScript

```ts
db.orm.routed; // { target: "standby", standby: "eu" }
```

::tab Go

```go
db.Routed() // store.Route{Target: "standby", Standby: "eu"}
```

::end-tabs

## Redis client

A Redis datasource's module exports a `UnifiedDb` with one `kv.Store` per model, `redis` (the adapter), `lib` (the name of the function library, `udb_DATASOURCE`) and `close()`. It has no `transaction`, `read` or `as`.

```ts
export class UnifiedDb {
  readonly redis: kv.RedisAdapter;
  readonly lib = "udb_tasks";
  readonly task: kv.Store<Task, TaskCreate, string, TaskWhere, TaskUnique, TaskUpdate>;
  readonly sessionCache: kv.Store<SessionCache, SessionCacheCreate, string, SessionCacheWhere, SessionCacheUnique, SessionCacheUpdate>;
  readonly productCache: kv.Store<ProductCache, ProductCacheCreate, rt.IntInput, ProductCacheWhere, ProductCacheUnique, ProductCacheUpdate>;
  readonly rateLimit: kv.Store<RateLimit, RateLimitCreate, string, RateLimitWhere, RateLimitUnique, RateLimitUpdate>;
  close(): void;
}
```

Per model it generates the row interface, `…Create` (a whole row), `…Update` (every field but the key, optional), `…Where` (the fields a key or an index orders) and `…Unique` (the key or a unique value).

A key of one field is its value. A key of several fields is an object of them: `db.member.get({ teamId: 1, userId: "u1" })`.

### Redis store methods

Every call is one `FCALL udb_DATASOURCE_OP 0 Model …` of the function library `udb push` loads, so a reader sees the old row or the new one, with its unique values and index entries, never a mix. A server the schema was never pushed to answers with `Configuration`: ``the server has no function …: run `udb push` ``.

Before anything is sent, the client refuses as `Invalid`: a field the model does not have, a value of the wrong type, a value that is not one of an enum's, a null key, and, in `set` and `create`, a missing required field that has no default.

### `get()`

The row with a key.

```ts
get(key: Key): Promise<Row | null>;
```

**Returns** the row, or `null`. **Sends** `FCALL udb_tasks_get`.

::tabs client

::tab TypeScript

```ts
const session = await tasks.sessionCache.get("t-zed");
```

::tab Go

```go
row, err := db.Session.Get(ctx, "abc") // nil when there is none
```

::end-tabs

### `set()`

Writes a whole row, replacing any row with its key.

```ts
set(row: Create): Promise<void>;
```

A field left out takes its default, or null. Starts the model's `@@ttl` anew. **Sends** `FCALL udb_tasks_set`.

::tabs client

::tab TypeScript

```ts
await tasks.task.set({ id: "task-1", kind: "email", status: "queued", payload: { to: "zed@example.com" }, attempts: 0 });
```

::tab Go

```go
err := db.Session.Set(ctx, cache.SessionInput{Token: "abc", CustomerId: 7, Tier: cache.Tiergold})
```

::end-tabs

### `create()` (Redis)

Writes a new row.

```ts
create(row: Create): Promise<Row>;
```

**Returns** the row with its defaults filled in. **Errors** `Conflict` when its key or a unique value is taken; `Constraint` when a relation refuses it. **Sends** `FCALL udb_tasks_create`.

::tabs client

::tab TypeScript

```ts
const limit = await tasks.rateLimit.create({ client: "zed", hits: 1 });
```

::tab Go

```go
made, err := db.Session.Create(ctx, cache.SessionInput{Token: "abc", CustomerId: 7})
```

::end-tabs

### `update()` (Redis)

Changes the fields given of the row with a key.

```ts
update(key: Key, changes: Update): Promise<Row | null>;
```

**Returns** the row after the change, or `null` when there is none. The key is not changed. **Sends** `FCALL udb_tasks_update`.

::tabs client

::tab TypeScript

```ts
await tasks.task.update("task-1", { status: "done", attempts: 1 });
```

::tab Go

```go
f := cache.SessionFields
row, err := db.Session.Update(ctx, "abc", f.CustomerId.Set(8), f.SeenAt.SetNull())
```

::end-tabs

### `findUnique()` (Redis)

The one row with a key or unique value.

```ts
findUnique(where: Unique): Promise<Row | null>;
```

**Returns** the row, or `null`. **Sends** `FCALL udb_tasks_find` with `take` 1. Go has no counterpart: use `Find` with a condition on the unique field.

```ts
const limit = await tasks.rateLimit.findUnique({ client: "zed" });
```

### `findMany()` (Redis)

The rows that pass every condition.

```ts
findMany(query: { where?: Where; take?: number; skip?: number; desc?: boolean } = {}): Promise<Row[]>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `Where` | Per field, a value (equality) or `{ equals, not, lt, lte, gt, gte }`. |
| `take` | `number` | At most this many rows. A whole number, 1 or more. |
| `skip` | `number` | Pass over this many rows first. Needs `@@paging(offset)` and a `take`; `skip + take` is at most the model's `max`. Skipped rows are read and thrown away each time. |
| `desc` | `boolean` | The index's order the other way. |

**Returns** the rows, in the order of the index that answers the query.

**Errors** `Invalid`, `no key, unique value or index answers this query`, from the server: it refuses a query no key, unique value or index answers instead of walking every row. `Invalid` for `skip` on a model without `@@paging(offset)`. **Sends** `FCALL udb_tasks_find`.

::tabs client

::tab TypeScript

```ts
// `visit` has `@@index([customerId, at])` in clients/typescript/test/kv/cache.udb;
// examples/store's Redis models have no index, so only their key answers a query.
const recent = await db.visit.findMany({ where: { customerId: 7, at: { gte: 5n } }, take: 20, desc: true });
```

::tab Go

```go
f := cache.VisitFields
rows, err := db.Visit.Find(ctx, cache.Query{Where: []cache.Cond{f.CustomerId.Eq(7)}, Take: 20, Desc: true})
```

::end-tabs

### `findPage()`

One page of rows and the cursor of the next, on a model with `@@paging(cursor)`.

```ts
findPage(query: { where?: Where; take: number; after?: string | null; desc?: boolean }): Promise<{ rows: Row[]; next: string | null }>;
```

| Option | Type | Description |
| --- | --- | --- |
| `where` | `Where` | As `findMany`. |
| `take` | `number` | Required. The page size. |
| `after` | `string \| null` | The `next` of the page before. |
| `desc` | `boolean` | As `findMany`. |

**Returns** the rows and `next`, `null` at the end. The cursor is the index entry the page stopped at, so rows written or removed between two pages neither repeat nor hide a row that stayed. It belongs to its `where` and `desc`.

**Errors** `Invalid` on a model without `@@paging(cursor)`, without `take`, or with a cursor of another query. **Sends** `FCALL udb_tasks_find` with `page`.

::tabs client

::tab TypeScript

```ts
// `visit` has `@@paging(cursor, offset, max: 50)` in clients/typescript/test/kv/cache.udb.
const first = await db.visit.findPage({ where: { customerId: 7 }, take: 20 });
const rest = await db.visit.findPage({ where: { customerId: 7 }, take: 20, after: first.next });
```

::tab Go

```go
q := cache.Query{Where: []cache.Cond{cache.VisitFields.CustomerId.Eq(7)}, Take: 20}
page, next, err := db.Visit.FindPage(ctx, q)
q.After = next
page, next, err = db.Visit.FindPage(ctx, q)
```

::end-tabs

### `count()` (Redis)

How many rows pass every condition.

```ts
count(query: { where?: Where } = {}): Promise<number>;
```

**Sends** `FCALL udb_tasks_count`.

::tabs client

::tab TypeScript

```ts
const visits = await db.visit.count({ where: { customerId: 7 } });
```

::tab Go

```go
n, err := db.Visit.Count(ctx, cache.VisitFields.CustomerId.Eq(7))
```

::end-tabs

### `delete()` (Redis)

Removes the row with a key, and what its relations say goes with it.

```ts
delete(key: Key): Promise<boolean>;
```

**Returns** `false` when there was none. **Sends** `FCALL udb_tasks_delete`.

::tabs client

::tab TypeScript

```ts
await tasks.rateLimit.delete("zed");
```

::tab Go

```go
gone, err := db.Session.Delete(ctx, "abc")
```

::end-tabs

### `ttl()`

Seconds until a row is removed.

```ts
ttl(key: Key): Promise<number | null | undefined>;
```

**Returns** the seconds; `null` when the row stays; `undefined` when there is no row. **Sends** `FCALL udb_tasks_ttl`. Go has no counterpart.

```ts
const left = await tasks.sessionCache.ttl("t-zed");
```

### `expire()`

Sets or clears a row's expiry.

```ts
expire(key: Key, seconds: number | null): Promise<boolean>;
```

| Parameter | Type | Description |
| --- | --- | --- |
| `seconds` | `number \| null` | Remove the row after this many seconds (a whole number, 1 or more), or keep it for good with `null`. |

**Returns** `false` when there is no row. **Sends** `FCALL udb_tasks_expire`.

::tabs client

::tab TypeScript

```ts
await tasks.rateLimit.expire("zed", null); // keep it for good
```

::tab Go

```go
kept, err := db.Session.Expire(ctx, "abc", 0) // 0: keep it for good
```

::end-tabs

### Redis routines

A function or procedure over Redis models is an export, like a PostgreSQL one, and one call of the library's `fn_NAME` function. `examples/store`'s `tasks` datasource declares none; for a schema that does:

```ts
import { forget, mark, visits } from "./unified_db_cache.ts";

const count = await visits(db, { customerId: 7 }); // Promise<bigint | null>
await forget(db, { customerId: 7 });
await mark(db, { customerId: 7, note: "seen" });    // a loop with `chunk`
```

A procedure whose loop has `chunk` is repeated by the client, one call per chunk, until the rows are done. Each call is alone and whole; the calls together are not, so another client's writes may fall between two of them and a failure leaves the earlier chunks made.

## Query options

### Conditions (`where`)

A `where` object names fields. Each field takes a value (equality) or an object of operators. All entries of one object must hold.

```ts
await db.product.findMany({ where: { id: { in: [1, 3] } } });
await db.category.findMany({ where: { parentId: null } });
await db.customer.findMany({
  where: { orders: { some: { status: "paid" } }, name: { startsWith: "a", mode: "insensitive" } },
});
```

| Operator | On | Meaning |
| --- | --- | --- |
| a bare value | fields typed `Filter` or `TextFilter` | Equal. `null` tests for NULL. |
| `equals`, `not` | every scalar | Equal, not equal. `equals: null` is `IS NULL`; `not: null` is `IS NOT NULL`. |
| `lt`, `lte`, `gt`, `gte` | every scalar | Comparison. With `null` these are `Invalid`. |
| `in`, `notIn` | every scalar | At most 1000 values. An empty `in` matches nothing; an empty `notIn` everything. |
| `contains`, `startsWith`, `endsWith` | `Text`, `Varchar` | `LIKE`. `%`, `_` and `!` in the value match themselves. |
| `mode` | `Text`, `Varchar` | `"default"` or `"insensitive"` (`ILIKE`) for the three above. |
| `member` | a field of a declared `type` | Conditions on members of the JSON value. |
| `AND`, `OR` | the model | A list of conditions. An empty `AND` matches every row; an empty `OR` none. |
| `NOT` | the model | One condition, inverted. |
| `some`, `every`, `none` | a to-many relation | At least one related row matches; no related row fails; no related row matches. |
| `is`, `isNot` | a to-one relation | The related row exists and matches (`{}` matches any); no related row matches. |

A plain object is always read as a set of operators, so fields whose values are objects (`Decimal`, `Interval`, `Json`, `File`, a declared `type`) are compared with `{ equals: … }`. Relation conditions nest at most 8 deep.

A field of a declared `type` takes `member`, with the type's members as keys. Members of type `Bool`, `Int`, `Float`, `Text` or an enum take a value, `null`, or `equals`, `not`, `lt`, `lte`, `gt`, `gte`; list and `Json` members cannot be filtered. A missing member compares as null. A `Float` member is compared through `CAST(JSON_VALUE(…) AS DOUBLE)`; no test in the repository runs that statement against a server.

```ts
await db.product.findMany({ where: { specs: { member: { weightG: { gte: 100 }, color: null } } } });
```

### Include

`include` loads relations. Each entry is `true` or an object with `where`, `orderBy`, `take`, `skip` and a further `include` (`cursor` is not available inside `include`).

```ts
const roots = await db.category.findMany({
  where: { parentId: null },
  include: { children: { orderBy: { id: "asc" } } },
});
```

Relation fields are optional on the row type and present only when included. A to-many relation is a list; a to-one relation is the row or `null`, and `take` does not apply to it. Go fills relations after the query with [`Load…`](/docs/clients/go) methods instead.

### Select

`select` (`{ field: true, … }`, scalar fields only) limits the columns read and returned. The runtime accepts it wherever `include` is accepted, but the generated `Delegate` argument types do not declare it; use it through `db.orm`:

```ts
await db.orm.findMany("Customer", {
  select: { name: true },
  include: { orders: { select: { id: true, total: true } } },
});
```

### Nested writes

Relation fields in `data` of `create` and `update` take nested writes:

| Verb | In `create` | In `update` | Meaning |
| --- | --- | --- | --- |
| `create` | yes | yes | Create the related row or rows. |
| `connect` | yes | yes | Point at existing rows, by unique key. `NotFound` when one does not exist. |
| `disconnect` | no | when the foreign key is nullable | Clear the link: `true` on the side that holds the key, unique keys on the other side. |
| `delete` | no | on the side that does not hold the key | Delete related rows, by unique key. |

The side that holds the foreign key takes one `create` or one `connect`; the other side takes one or a list.

```ts
await db.order.create({
  data: { id: 102, customer: { connect: { id: 1 } }, items: { create: [{ productId: 1, qty: 2, unitPrice: 25 }] } },
});
```

### Defaults

Fields `create` data leaves out are filled as follows:

| Default in the schema | Filled by |
| --- | --- |
| `uuid()` | the client: a random version 4 UUID |
| `now()` | the client: the current time, in microseconds |
| a literal | the client: the literal |
| a function call, such as `objectId()` | the database |
| none, nullable | the client sends NULL |
| none, required | `Invalid`: `` `Product.name` is required `` |

The Go client fills none itself and leaves every default to the database.

## Value types

| UDB type | Row type (read) | Input type (written) | Notes |
| --- | --- | --- | --- |
| `Bool` | `boolean` | `boolean` | |
| `Int` | `bigint` | `rt.IntInput` = `bigint \| number` | A `number` must be a safe integer; a `bigint` must fit 64 bits. |
| `Float` | `number` | `number` | Must be finite. |
| `Text`, `Varchar(n)` | `string` | `string` | |
| `Uuid` | `string` | `string` | Read lower-case with hyphens. Written in any case, hyphens optional. |
| `Decimal(p, s)` | `rt.Decimal` | `rt.Decimal` | `{ coefficient: bigint; scale: number }`: the value is `coefficient / 10^scale`. |
| `Bytes` | `Uint8Array` | `Uint8Array` | |
| `Timestamp`, `Timestamp(p)` | `bigint` | `rt.TimestampInput` = `bigint \| Date` | Microseconds since the Unix epoch, UTC. A `Date` is written at millisecond precision. |
| `Date` | `number` | `number` | Whole days since 1970-01-01. |
| `Time`, `Time(p)` | `bigint` | `rt.IntInput` | Microseconds since midnight. |
| `Interval` | `rt.Interval` | `rt.Interval` | `{ months: number; micros: bigint }`. |
| `Json` | `rt.Json` (`unknown`) | `rt.Json` | Any JSON value. An integer beyond 2^53 reads as a `bigint`. |
| an enum | a union of its values | the same | `type OrderStatus = "pending" \| "paid" \| "cancelled"`. |
| a declared `type` | an interface | the same | Stored as one JSON column; the database checks its shape. |
| `T[]` | `T[]` | `T[]` | A list of a declared type is one JSON column. |
| `Vector(n)` | `number[]` | `number[]` | Exactly `n` finite numbers. |
| `File` | `rt.Value` | `rt.Value` | Stays in wire form. Writing one to PostgreSQL is `Invalid`. |

A nullable field is `T | null`. Writing `null` or leaving a nullable field out stores NULL. JSON `null` in a `Json` field and SQL NULL both read as `null`. Timestamps and dates before the year 0100 are not read: the runtime throws `Protocol`.

A declared `type` becomes an interface, plus a `…Where` interface for `member` conditions. A nullable member is optional and may be `null`. A `[key] T` line becomes an index signature:

```ts
export interface Specs {
  weightG: rt.IntInput;
  color?: string | null;
  [attribute: string]: string | rt.IntInput | null | undefined;
}
```

Field names are kept exactly as the schema spells them. A field cannot be named `AND`, `OR`, `NOT` or like a property every JavaScript object inherits (`constructor`, `toString`, `__proto__`, …); `udb generate` refuses the schema.

## Errors

### `UnifiedDbError`

Every failure the runtime raises.

```ts
export class UnifiedDbError extends Error {
  readonly code: string;
  readonly requestId?: string;
  readonly retryAfterMs?: number;
}
```

`message` is `CODE: text`. A PostgreSQL error keeps the server's message with the SQLSTATE appended.

| Code | Raised when |
| --- | --- |
| `Invalid` | An argument is wrong: unknown model, field, option or operator; a value of the wrong type; a call not allowed where it is made. Nothing was sent. On Redis, also a refusal of the library. |
| `NotFound` | `update`, `delete`, `patchJson`, or a nested `connect`, `disconnect` or `delete` names a record that does not exist. |
| `Constraint` | SQLSTATE class `23` (unique, foreign key, not null, check). On Redis, a relation refused the write. |
| `Conflict` | SQLSTATE `40001` or `40P01`. On Redis, a key or unique value is taken. |
| `Validation` | Any other SQLSTATE, including a routine's `raise` and a permission the database denies. Also a rule the client checks inside `as`. |
| `Transport` | The driver failed without an SQLSTATE, a Redis command failed for a reason that is not the library's, or an action's queued Redis writes could not all be made. |
| `CommitUnknown` | The connection failed while a commit was sent. `requestId` is set. |
| `Protocol` | A reply could not be read. |
| `Configuration` | A Redis connection is missing for an action or a drain, or the Redis server has no function library: run `udb push`. |
| `ResourceLimit` | A graph traversal asked for more than 8 hops. |
| `Busy`, `Range`, `Raised` | Refusals of the Redis function library: a push is rebuilding indexes; an integer out of exact range or a division by zero in a routine; a routine's `raise`. |

```ts
try {
  await restock(db, { productId: 1, amount: 0 });
} catch (error) {
  // message: "Validation: restock amount must be positive (SQLSTATE …)"
  const text = /^\w+: (.*) \(SQLSTATE \w+\)$/s.exec((error as Error).message)?.[1];
}
```

Two failures are a plain `Error`, not a `UnifiedDbError`: the runtime loading on a JavaScript engine without `JSON.rawJSON`, and a generated file whose schema model version the runtime does not read.

## Read routing

With `standbys` or `reader` given to `createClient`:

| Call | Goes to |
| --- | --- |
| `findMany`, `findFirst`, `findUnique`, `count`, `aggregate`, `groupBy`, `search`, `nearest`, `traverse`, `reach`, outside a transaction | a standby |
| a function proven to only read, outside a transaction | a standby |
| `read(…)`, `as(…, …, { read: true })`, `orm.readRaw` | a standby |
| every write, procedure, action, any other function | the primary |
| `orm.queryRaw`, `orm.executeRaw` | the primary |
| anything inside `transaction` or `as` | the primary |
| a read of a `@@storage(MemoryOnly)` model | the primary |

A single read that fails on a standby with `Conflict` or `Transport` is retried once on the primary. The rules every client follows are on [the overview](/docs/clients).

## Limits

- One connection per adapter and one operation at a time. There is no pool and no reconnect.
- A cursor pages by primary key only. `groupBy` has no `HAVING`.
- `createMany` sends one `INSERT` per record. `upsert` is a lookup then a write, not `ON CONFLICT`.
- When an include tree cannot be read in one statement, related rows of all parents are read and then sliced per parent in memory.
- A JSON number with a fraction is read as a double.
- The typed model methods do not declare `select`.
