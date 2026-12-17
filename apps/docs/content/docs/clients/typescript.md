# TypeScript client

The generated TypeScript client is one module per datasource: a typed model API over PostgreSQL, or a key-value store API over Redis. It runs on runtime and adapter files that `udb generate` copies into the project, so no client package is installed.

For generator blocks, the files written and the concepts shared with Go, see [the overview](/docs/clients).

## Requirements

- The runtime is TypeScript source that is imported directly (`import … from "./unified_db.ts"`). The runtime's own `package.json` asks for Node 22.18 or later; Bun runs it too.
- The runtime needs `JSON.rawJSON` and source access in `JSON.parse`, which it uses to keep 64-bit integers exact. Without them `runtime/values.ts` throws when it is loaded: `the unified-db runtime needs JSON.rawJSON and JSON.parse source access (Node 22+, Bun 1.2+)`.
- Each adapter imports its driver. Install the one you use: `pg` for `node-postgres`, `postgres` for `postgres-js`, `redis` for `node-redis`. The `bun` adapter uses Bun's built-in `SQL` and needs nothing.

## Adapters

An adapter wraps one driver connection. The files are in `adapters/` and are yours to edit.

| File | Function | Driver | Takes |
| --- | --- | --- | --- |
| `adapters/node-postgres.ts` | `nodePostgres(connection)` | `pg` | a PostgreSQL URL or a `pg.ClientConfig` |
| `adapters/bun.ts` | `bunSql(url)` | `SQL` from `bun` | a PostgreSQL URL |
| `adapters/postgres-js.ts` | `postgresJs(url, options?)` | `postgres` | a PostgreSQL URL and postgres.js options |
| `adapters/node-redis.ts` | `nodeRedis(client)` | `redis` | a connected node-redis client |

```ts
export async function nodePostgres(connection: string | pg.ClientConfig): Promise<Adapter>;
export async function bunSql(url: string): Promise<Adapter>;
export async function postgresJs(url: string, options?: postgres.Options<{}>): Promise<Adapter>;
export function nodeRedis(client: Client): RedisAdapter;
```

A PostgreSQL adapter is one connection that runs one statement at a time. Parameters arrive as PostgreSQL text, and every value comes back as text with its column's type OID; the runtime reads the text itself, so 64-bit integers, decimals and microseconds are the same on every driver.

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
```

A failed statement must throw an error whose `code` is the five-character SQLSTATE. An adapter for another driver is a new file of the same shape.

Things to know about the shipped adapters:

- **One connection, never recycled.** The runtime sets the session up once (UTC, ISO date and interval styles, hex `bytea`, and a tenant's search path). The `postgres-js` and `bun` adapters set `max: 1` and turn off idle and lifetime limits; once their connection closes, every later query fails with `the database connection was closed; connect again`. `postgresJs` ignores the options `max`, `max_lifetime`, `idle_timeout` and `onclose`.
- **`bun` inlines parameters.** Bun's `SQL` returns binary results without type information, so the adapter runs statements over the simple query protocol. Each parameter is written into the statement as an `E'…'` literal with backslashes and quotes doubled. Each distinct statement is described once with `PREPARE` for its result types (one extra round trip the first time it is seen), and a statement that returns rows is wrapped so that each row also carries its column names.
- **`node-postgres`** swallows the client's `error` event, so a dropped connection fails the next query and does not crash the process.

A Redis adapter is three functions:

```ts
export interface RedisAdapter {
  /** Runs one command, such as `["FCALL", name, "0", …]`, and resolves to its reply. */
  command(args: string[]): Promise<unknown>;
  /** Runs the commands as one MULTI/EXEC transaction and resolves to their replies. */
  multi(commands: string[][]): Promise<unknown[]>;
  close(): void;
}
```

## Constructing a client

### One PostgreSQL datasource

```ts
import { createClient } from "./unified_db_store.ts";
import { nodePostgres } from "./adapters/node-postgres.ts";

const db = await createClient(nodePostgres(process.env.STORE_DATABASE_URL!));
try {
  // …
} finally {
  db.close();
}
```

```ts
export async function createClient(
  adapter: Adapter | Promise<Adapter>,
  options?: {
    tenant?: string;
    strictShards?: boolean;
    redis?: RedisAdapter | Promise<RedisAdapter>;
    standbys?: { NAME?: Adapter | Promise<Adapter> };
    reader?: Adapter | Promise<Adapter>;
  },
): Promise<UnifiedDb>;
```

Only `tenant` is always there. The others are generated when the schema needs them:

| Option | Generated when | Meaning |
| --- | --- | --- |
| `tenant` | always | `@@tenant` models read and write that tenant's tables (schema `t_TENANT`). The name is 1 to 40 lower-case letters, digits and underscores, starting with a letter. A tenant without a schema is refused: `tenant acme has no schema; create it with udb push --tenant acme`. |
| `strictShards` | a model has `@@shard(key: …)` | Refuse, instead of warn about, a query on a sharded model that does not pin its key. |
| `redis` | an action writes a Redis model | The Redis connection the actions' queued writes are made over. `db.close()` does not close it. |
| `standbys` | the `cluster` block has a standby with a `url` | A connection per standby, by the schema's standby names. One left out is not read from. |
| `reader` | the `cluster` block has `reader` | A connection to the read endpoint, read from like a standby. |

If connecting fails, the adapter's connection is closed before the error is thrown.

### One Redis datasource

```ts
import { createClient as redis } from "redis";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db.ts";

const db = await createClient(nodeRedis(await redis({ url }).connect()));
```

```ts
export async function createClient(adapter: kv.RedisAdapter | Promise<kv.RedisAdapter>): Promise<UnifiedDb>;
```

### Several datasources

A generator that holds several datasources writes `unified_db_NAME.ts` for each and a `unified_db.ts` that opens them together:

```ts
import { createClient } from "./unified_db.ts";
import { signIn } from "./unified_db_store.ts";

const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(process.env.IDENTITY_DATABASE_URL!),
  store: nodePostgres(process.env.STORE_DATABASE_URL!),
  tasks: nodeRedis(await redis({ url: process.env.TASKS_REDIS_URL! }).connect()),
});
```

The argument has one adapter per datasource, keyed by the schema's datasource names. The result has one client per datasource under the same names, and `close()`, which closes all of them. When a PostgreSQL datasource has actions that write a Redis datasource the same generator holds, its client is given that datasource's adapter as its `redis` option.

They are separate databases: no transaction spans two of them.

## The `UnifiedDb` class (PostgreSQL)

| Member | Present when | What it is |
| --- | --- | --- |
| `orm` | always | The `rt.Orm` the client runs on: the same operations by model name, raw SQL, `drain`, `routed`. |
| one member per model | always | An `rt.Delegate`, named after the model with a lower-case first letter (`db.orderItem`). A mirrored model is an `rt.Mirror`: the read methods only. |
| `transaction(work)` | always | One read-write transaction. |
| `read(work)` | always | One transaction that only reads. |
| `as(auth, work, options?)` | the schema declares roles | One transaction as a role. |
| `shard(value)` | a model has `@@shard(key: …)` | The same client limited to one shard key value. |
| `cluster.status()` | the datasource has a `cluster` block | The cluster as the server reports it. |
| `fn`, `action` | the schema has routines | Deprecated positional forms of the routine exports. |
| `close()` | always | Closes the adapter's connection, and the standbys' connections. |

A model whose member name would be `orm`, `redis`, `transaction`, `read`, `close`, `connect`, `constructor`, `fn`, `action` (or `cluster`, with a cluster block) is refused by `udb generate`: rename the model.

## Model methods

Every model accessor is a `Delegate<T>`. `T` bundles the model's generated types: for a model `Product`, the row `Product`, `ProductWhere`, `ProductUnique`, `ProductCreate`, `ProductUpdate`, `ProductInclude`, and the union of its scalar field names.

```ts
findMany(args?: FindArgs<T>): Promise<T["model"][]>;
findFirst(args?: FindArgs<T>): Promise<T["model"] | null>;
findUnique(args: { where: T["unique"]; include?: T["include"] }): Promise<T["model"] | null>;
create(args: { data: T["create"]; include?: T["include"] }): Promise<T["model"]>;
createMany(args: { data: T["create"][] }): Promise<number>;
update(args: { where: T["unique"]; data: T["update"]; include?: T["include"] }): Promise<T["model"]>;
upsert(args: { where: T["unique"]; create: T["create"]; update: T["update"]; include?: T["include"] }): Promise<T["model"]>;
delete(args: { where: T["unique"]; include?: T["include"] }): Promise<T["model"]>;
updateMany(args: { where?: T["where"]; data: T["update"] }): Promise<number>;
deleteMany(args?: { where?: T["where"] }): Promise<number>;
count(args?: { where?: T["where"] }): Promise<number>;
aggregate(args: AggregateArgs<T>): Promise<AggregateResult>;
groupBy(args: AggregateArgs<T> & { by: T["field"][] }): Promise<(AggregateResult & { by: Record<string, unknown> })[]>;
search(index: string, text: string, limit: number): Promise<{ record: T["model"]; score: number }[]>;
nearest(field: T["field"], vector: number[], args: { limit: number; metric?: "cosine" | "l2" | "ip"; where?: T["where"] }): Promise<{ record: T["model"]; distance: number }[]>;
patchJson(where: T["unique"], field: T["field"], path: string, replacement?: unknown): Promise<void>;
traverse<R = unknown>(start: unknown[], args: { hops: number; inbound?: boolean }): Promise<R[]>;
readonly reach: { [field]: (start: unknown[], args: { hops: number }) => Promise<Target[]> };
```

```ts
interface FindArgs<T> {
  where?: T["where"];
  orderBy?: OrderBy<T["field"]>; // { field: "asc" | "desc" } or a list of them
  take?: number;
  skip?: number;
  cursor?: T["unique"];
  include?: T["include"];
}
```

| Method | Behaviour |
| --- | --- |
| `findMany` | The rows that match, ordered by `orderBy` with the primary key breaking ties. Without `orderBy`, in primary key order. |
| `findFirst` | `findMany` with `take: 1`; `null` when nothing matches. |
| `findUnique` | `where` must name exactly the primary key or one declared unique set (`@unique`, `@@unique`, a unique index). Anything else is `Invalid`. `null` when there is no such row. |
| `create` | Inserts one row and everything nested in `data`, in one transaction, and returns the row as stored (read back after the insert, so trigger changes show). |
| `createMany` | Inserts each record in one transaction and returns how many. It sends one `INSERT` per record. |
| `update` | Changes the row `where` names and returns it. `NotFound` when there is none. |
| `upsert` | A lookup followed by a create or an update, in one transaction. |
| `delete` | Deletes one row and returns it as it was. `NotFound` when there is none. |
| `updateMany` | Changes scalar fields of every matching row and returns how many. Nested writes are refused. |
| `deleteMany` | Deletes every matching row and returns how many. Without `where`, every row. |
| `count` | How many rows match. |
| `aggregate` | One row of aggregates. |
| `groupBy` | Aggregates per distinct combination of the `by` fields, ordered by those fields. There is no `HAVING`. |
| `search` | Full-text matches in a `@@search` index, best first. |
| `nearest` | Rows whose `Vector` field is nearest to `vector`, nearest first. |
| `patchJson` | Replaces, or removes, the value at a path inside a JSON field. |
| `traverse` | On an edge model: records reachable over the edge. |
| `reach.FIELD` | One function per traversal field of the model. |

`updateMany` and `deleteMany` with a relation condition first read the matching primary keys, then write by key in groups of 32.

Every method checks its arguments before anything is sent. An unknown option, field or operator is an `Invalid` error, not ignored.

### Conditions (`where`)

A `where` object names fields. Each field takes a value (equality) or an object of operators. All entries of one object must hold.

```ts
await db.product.findMany({ where: { id: { in: [1, 3] } }, orderBy: { id: "asc" } });
await db.category.findMany({ where: { parentId: null } });
await db.user.findMany({
  where: { posts: { some: { title: { contains: "hello", mode: "insensitive" } } } },
});
```

| Operator | On | Meaning |
| --- | --- | --- |
| a bare value | fields typed `Filter` or `TextFilter` | Equal. `null` tests for NULL. |
| `equals`, `not` | every scalar | Equal, not equal. `equals: null` is `IS NULL`; `not: null` is `IS NOT NULL`. |
| `lt`, `lte`, `gt`, `gte` | every scalar | Comparison. With `null` these are `Invalid`: only equality compares with NULL. |
| `in`, `notIn` | every scalar | A list of at most 1000 values. An empty `in` matches nothing; an empty `notIn` matches everything. |
| `contains`, `startsWith`, `endsWith` | `Text`, `Varchar` | Substring match. `%`, `_` and `!` in the value match themselves. |
| `mode` | `Text`, `Varchar` | `"default"` or `"insensitive"` (`ILIKE`) for the three matches above. |
| `member` | a field of a declared `type` | Conditions on members of the JSON value (below). |
| `AND`, `OR` | the model | A list of conditions. An empty `AND` matches every row; an empty `OR` none. |
| `NOT` | the model | One condition, inverted. |
| `some`, `every`, `none` | a to-many relation | At least one related row matches; no related row fails; no related row matches. |
| `is`, `isNot` | a to-one relation | The related row exists and matches (`{}` matches any); no related row matches. |

A plain object is always read as a set of operators. So fields whose values are objects have no equality shorthand and are compared with `{ equals: … }`: `Decimal`, `Interval`, `Json`, `File` and fields of a declared `type`.

Relation conditions nest at most 8 deep.

A field of a declared `type` takes `member`, with the type's members as keys. A member that is itself a declared type nests. Members of type `Bool`, `Int`, `Float`, `Text` or an enum take a value, `null`, or `equals`, `not`, `lt`, `lte`, `gt`, `gte`; list and `Json` members cannot be filtered. A missing member compares as null.

```ts
await db.profile.findMany({
  where: { contact: { member: { role: "ADMIN", visits: { gte: 3 }, phone: null } } },
});
```

A `Float` member is compared through `CAST(JSON_VALUE(…) AS DOUBLE)`. No test in the repository runs that statement against a server.

### Ordering and paging

- `orderBy` is `{ field: "asc" | "desc" }` or a list of such objects. Only scalar fields of the model can be named. The primary key is appended as the last terms.
- `take` and `skip` are non-negative integers.
- `cursor` is the primary key to start at, inclusive: an object with the primary key fields. It needs ordering by the primary key in one direction (or no `orderBy`). The type allows any unique key; the runtime refuses one that is not the primary key.

```ts
const page = await db.post.findMany({ cursor: { id: 3 }, orderBy: { id: "asc" }, take: 2 });
```

### Include

`include` loads relations. Each entry is `true` or an object with `where`, `orderBy`, `take`, `skip` and a further `include`. `cursor` is not available inside `include`.

```ts
const ann = await db.customer.findUnique({
  where: { id: 1 },
  include: { orders: { include: { items: true } } },
});
ann?.orders?.[0].items?.length;
```

Relation fields are optional on the row type and present only when included. A to-many relation is a list; a to-one relation is the row or `null`, and `take` does not apply to it.

On PostgreSQL a read and its whole include tree is one statement, so one snapshot: each relation is a correlated subquery that filters, orders and slices inside the statement. The runtime falls back to one statement per relation level, inside one transaction, when a level has more than 100 columns and nested includes together, or holds a `File` column.

### Select

`select` (`{ field: true, … }`, scalar fields only) limits the columns that are read and returned. The runtime accepts it wherever `include` is accepted, at the top level and inside an include, but the generated `Delegate` argument types do not declare it. It is part of the untyped `Orm` API:

```ts
await db.orm.findMany("Customer", {
  select: { name: true },
  include: { orders: { select: { id: true, total: true } } },
});
```

### Creating and updating

`ProductCreate` lists every scalar field. A field is optional when it is nullable, has a default, or is the foreign key of a relation the data can set. `ProductUpdate` lists every scalar field except the primary key, all optional. `undefined` entries are ignored.

Fields the data leaves out are filled as follows:

| Default in the schema | Filled by |
| --- | --- |
| `uuid()` | the client: a random version 4 UUID |
| `now()` | the client: the current time, in microseconds |
| a literal | the client: the literal |
| a function call, such as `objectId()` | the database |
| none, nullable | the client sends NULL |
| none, required | `Invalid`: `` `Product.name` is required `` |

Relation fields in `data` take nested writes:

| Verb | In `create` | In `update` | Meaning |
| --- | --- | --- | --- |
| `create` | yes | yes | Create the related row or rows. |
| `connect` | yes | yes | Point at existing rows, by unique key. `NotFound` when one does not exist. |
| `disconnect` | no | when the foreign key is nullable | Clear the link: `true` on the side that holds the key, unique keys on the other side. |
| `delete` | no | on the side that does not hold the key | Delete related rows, by unique key. |

The side that holds the foreign key takes one `create` or one `connect`. The other side takes one or a list.

```ts
const ann = await db.user.create({
  data: { email: "ann@example.com", name: "Ann", posts: { create: [{ id: 1, title: "Hello" }] } },
  include: { posts: true },
});
const cy = await db.user.upsert({
  where: { email: "cy@x" },
  create: { email: "cy@x", name: "Cy" },
  update: { name: "Cy" },
});
```

### Aggregates

```ts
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

```ts
const totals = await db.post.aggregate({ where: { authorId: bob.id }, count: true, sum: ["views"], max: ["id"] });
const groups = await db.post.groupBy({ by: ["views"], where: { views: { lte: 7 } }, count: true });
```

`count` is a `number`. The sum of an `Int` field is a `bigint`. Asking for nothing (no `by`, no `count`, no field list) is `Invalid`.

### Search, similarity and JSON patches

```ts
const hits = await db.product.search("product_text", "hammer or bolt", 5);
const near = await db.product.nearest("embedding", [1, 0, 0], { limit: 2 });
await db.user.patchJson({ email: "ann@x" }, "meta", "$.theme", "light");
```

- `search(index, text, limit)`: `index` is the name of one of the model's `@@search` indexes. `text` is PostgreSQL's web search syntax (words, `"phrases"`, `or`, `-word`). `score` is `ts_rank`.
- `nearest(field, vector, { limit, metric?, where? })`: `metric` is `"cosine"` (default), `"l2"` or `"ip"` (negative inner product). Rows without a vector are never returned. Needs the pgvector extension.
- `patchJson(where, field, path, replacement?)`: `path` starts with `$` and uses `.member` and `[index]` steps. Without `replacement` the value at the path is removed. Sibling paths are untouched.

### Graph

A traversal field such as `following Customer[] @edge(Follows.followee)` adds a function to the model's `reach`, typed by the model it reaches:

```ts
const followed = await db.customer.reach.following([1], { hops: 2 });   // Customer[]
const wishlist = await db.customer.reach.wishlist([1], { hops: 1 });    // Product[]
```

`start` lists the primary key values of the start record. The result is every record within `hops` steps, nearest first, without the start record when both ends of the edge are one model.

An edge model's own accessor has `traverse`, which walks the edge from its `from` model to its `to` model, or the other way with `inbound: true`. Its result type is the type argument you give it:

```ts
const followed = await db.follows.traverse<{ email: string }>([ann.id], { hops: 1 });
const followers = await db.follows.traverse<{ email: string }>([bob.id], { hops: 1, inbound: true });
```

Limits: more than 8 hops is a `ResourceLimit` error. An edge between two different models is walked one step, so `hops` is 0 or 1; more is `Invalid`.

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
| `Timestamp`, `Timestamp(p)` | `bigint` | `rt.TimestampInput` = `bigint \| Date` | Microseconds since the Unix epoch, UTC. A `Date` is written at millisecond precision. With a precision, the database rounds. |
| `Date` | `number` | `number` | Whole days since 1970-01-01. |
| `Time`, `Time(p)` | `bigint` | `rt.IntInput` | Microseconds since midnight. |
| `Interval` | `rt.Interval` | `rt.Interval` | `{ months: number; micros: bigint }`. |
| `Json` | `rt.Json` (`unknown`) | `rt.Json` | Any JSON value. An integer beyond 2^53 reads as a `bigint`. |
| an enum | a union of its values | the same | `type TaskKind = "email" \| "restock" \| "report"`. |
| a declared `type` | an interface | the same | Stored as one JSON column; the database checks its shape. |
| `T[]` | `T[]` | `T[]` | A list of a declared type is one JSON column. |
| `Vector(n)` | `number[]` | `number[]` | Exactly `n` finite numbers. |
| `File` | `rt.Value` | `rt.Value` | Stays in wire form. Writing one to PostgreSQL is `Invalid`. |

A nullable field is `T | null`. Writing `null` or leaving a nullable field out stores NULL. JSON `null` stored in a `Json` field and SQL NULL both read as `null`.

Timestamps and dates before the year 0100 are not read: the runtime throws a `Protocol` error for them.

A declared `type` becomes an interface, plus a `…Where` interface used by `member` conditions. A nullable member is optional and may be `null`. A `[key] T` line becomes an index signature. Inside JSON an `Int` member is a `number`, or a `bigint` beyond 2^53.

```ts
export interface Specs {
  weightG: rt.IntInput;
  color?: string | null;
  [attribute: string]: string | rt.IntInput | null | undefined;
}
```

Field names are kept exactly as the schema spells them. A field cannot be named `AND`, `OR`, `NOT` or like a property every JavaScript object inherits (`constructor`, `toString`, `__proto__`, …); `udb generate` refuses the schema.

## Transactions

```ts
transaction<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T>;
```

`work` runs in one transaction at `REPEATABLE READ`: committed if it resolves, rolled back if it throws.

```ts
await db.transaction(async (tx) => {
  await tx.post.update({ where: { id: 1 }, data: { title: "Hi" } });
  await tx.user.delete({ where: { email: "old@example.com" } });
});
```

- **Use `tx` inside.** A client is one connection that runs one operation at a time; calls started together queue. A call on the outer `db` from inside the callback waits for the transaction to end, so it never finishes.
- **Nested.** `tx.transaction(…)` runs its callback in the same transaction. There is no savepoint.
- **Conflicts are thrown, not retried.** A serialization failure or deadlock is the code `Conflict`; retry in a new transaction.
- **Unknown commit outcome.** If the connection fails while the commit is sent, the error code is `CommitUnknown` and `error.requestId` holds the id the commit was sent with. It is never retried.
- Outside `transaction`, every write method runs in a transaction of its own. A plain read without `include` is one statement and no transaction.

## Read-only transactions

```ts
read<T>(work: (tx: UnifiedDb) => Promise<T>): Promise<T>;
```

`work` runs in one `READ ONLY` transaction against one snapshot. With standbys it runs on one of them, chosen as a single read's is; with none usable, on the primary. The transaction is rolled back at the end: there is nothing to commit.

- `tx` refuses every write, procedure and action before anything is sent, with the `Invalid` error `this transaction only reads: a write, a procedure or an action is refused before anything is sent`.
- A raw statement or a function that writes is refused by the server (SQLSTATE `25006`).
- A `@@storage(MemoryOnly)` model is refused while the transaction is on a standby, which does not have its table.
- A standby that fails part-way is not retried on the primary: `work` would run twice.
- Inside a transaction, `tx.read(…)` runs its callback in the same transaction through a client that refuses writes.

## Running as a role

`as` and the `Auth` type are generated when the schema declares roles.

```ts
as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>, options?: { read?: boolean }): Promise<T>;
```

`Auth` follows the schema:

```ts
// auth { userId Int }   with roles reader and editor
export type Auth = { role: "reader" | "editor"; userId: rt.IntInput };

// auth from Customer { userId = id  role = role }
export type Auth = { userId: rt.IntInput };
```

```ts
const asAnn = { userId: 1 };
const orders = await db.as(asAnn, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }));
await db.as(asAnn, (tx) => tx.order.create({ data: { id: 101, customerId: 1 } }));
const seen = await db.as(asAnn, (tx) => tx.order.findMany(), { read: true });
```

- `work` runs in one transaction. The role is entered with `SET LOCAL ROLE`, and each auth value is set with `set_config('udb.NAME', value, true)`, so both end with the transaction. A value that is `null` or left out stays unset.
- Auth values are a `string`, `number`, `bigint`, `boolean` or `Date`.
- With `auth from Model`, the row is read first, in the same transaction and as the program's own login. No such row is `Invalid`: ``no `Customer` has id 99``.
- A role the schema does not declare, a name that is not an auth value, or a missing key is `Invalid`. These argument checks throw when `as` is called, before a promise is returned.
- `as` cannot be called inside a transaction: ``call `as` on the client, not inside a transaction``.
- `{ read: true }` runs the transaction as `read` does. With `auth from Model`, the row is read on the primary first, in a transaction of its own.

With `rules "client"` or `rules "both"` on the datasource, `tx` applies the role's rules to every statement itself. A denied operation is the code `Validation` with a `permission denied: …` message, and a row that fails a rule aborts its statement in the database. Calls the client cannot check are refused inside `as` with ``permission denied: … is not checked by the client; run it outside `as` ``: `queryRaw`, `readRaw`, `executeRaw`, functions, procedures, actions, `traverse`, `reach`, `search` and `patchJson`. With `rules "client"` no database role is switched to.

## Functions, procedures and actions

Each function, procedure and action is a named export of the generated module of the datasource that runs it. The client is the first argument and the arguments are passed by name. A routine without parameters takes the client alone.

```ts
import { createClient, orderTotal, ordersOf, payOrder, restock } from "./unified_db_store.ts";

const total = await orderTotal(db, { orderId: 100 }); // Promise<bigint | null>
await restock(db, { productId: 1, amount: 50 });      // Promise<void>
await payOrder(db, { orderId: 100 });
await db.transaction((tx) => payOrder(tx, { orderId: 101 }));
```

| Routine | Statement | Result type |
| --- | --- | --- |
| `function f(…): T` | `SELECT "public"."f"($1, …)` | `Promise<T \| null>` |
| `procedure p(…)` | `CALL "public"."p"($1, …)` | `Promise<void>` |
| action without a result | `SELECT "public"."a"($1, …)::text` | `Promise<void>` |
| action returning a value | the same | `Promise<T \| null>` |
| action returning one row | the same | `Promise<Model \| null>` |
| action returning rows | the same | `Promise<Model[]>` |

Arguments are encoded as the schema types them and sent as parameters. On a datasource that routes reads, a function proven to only read may run on a standby; every other routine runs on the primary.

`db.fn.NAME(…)` and `db.action.NAME(…)` take the same values in order and call the export. They are marked `@deprecated`.

`udb generate` refuses a routine named like a JavaScript reserved word or like a name the module holds itself (`SCHEMA`, `UnifiedDb`, `createClient`, `connect`, `rt`, `REDIS_MODELS`), and a parameter named like a reserved word.

### Actions that write Redis

An action runs in one PostgreSQL transaction. The Redis writes it makes are queued in that transaction as rows of the outbox table and made once it commits. They are not part of the transaction.

```ts
// `store` and `tasks` come from the createClient of several datasources above, which
// passes the `tasks` adapter to the `store` client as its `redis` option.
const customer = await signIn(store, { customerId: 900, token: "t-zed-2" }); // Customer | null
await signOut(store, { token: "t-zed-2" });
```

- The client must have been given `redis`; otherwise the code is `Configuration`: ``action `signIn` writes redis: pass `redis` to createClient``.
- Such an action cannot run inside `transaction` or `as` (`Invalid`).
- An action that raises writes nothing: PostgreSQL rolls back and nothing is queued.
- If a queued write cannot be made, the action throws the code `Transport` with ``postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain``. Nothing is lost.

```ts
drain(): Promise<{ made: number; failed: number; stuck?: string }>;
```

`db.orm.drain()` makes the queued writes, in the order of their versions, and removes each from the outbox once it is made. One drain runs at a time for a database; another waits for it up to five seconds. A write that fails is recorded with its error and stays queued; `stuck` is the first failure's message. Call it on the client, not inside a transaction.

An action that writes no Redis model has none of these limits and may run inside `transaction`.

## Read routing

With `standbys` or `reader` given to `createClient`:

| Call | Goes to |
| --- | --- |
| `findMany`, `findFirst`, `findUnique`, `count`, `aggregate`, `groupBy`, `search`, `nearest`, `traverse`, `reach`, outside a transaction | a standby |
| a function proven to only read, outside a transaction | a standby |
| `read(…)` and `as(…, …, { read: true })` | a standby, for the whole transaction |
| every write, procedure, action, any other function | the primary |
| `db.orm.queryRaw`, `executeRaw` | the primary |
| anything inside `transaction` or `as` | the primary |
| a read of a `@@storage(MemoryOnly)` model | the primary |

`createClient` checks with `pg_is_in_recovery()` that the first adapter is the primary and each other one a standby, and closes every connection it opened if not. A name that is not a standby of the schema's cluster block is `Invalid`.

`db.orm.routed` says where the last read that could be routed went:

```ts
type Route = {
  target: "primary" | "standby";
  standby?: string;
  pinned?: "after-write" | "lag" | "standby-error" | "no-standbys";
};
```

`pinned` says why a read stayed on the primary: no standby shows this client's last write yet (`after-write`), none is within its lag bound (`lag`), a standby failed (`standby-error`), or the client has none.

## Shards and tenants

`db.shard(value)` returns the same client limited to one shard key value. Every read and write of a `@@shard(key: …)` model gets `key = value`, and a create fills the key; a key that names another value is `Invalid`. Reference and unsharded models are unchanged. Inside a transaction, call `shard` on `tx`.

Without `shard`, a query on a sharded model that does not pin its key (to a value, an `equals`, or an `in` list) runs on every node. The client warns once per model with `console.warn`, or refuses the query with `strictShards: true`.

`tenant` is set for the whole session, so one client serves one tenant.

## Cluster status

```ts
const status: ClusterStatus = await db.cluster.status();
```

One read-only statement, the one `udb stats` and `udb cluster check` send, run on this connection as its role. `ClusterStatus` holds the server's role and position, its standbys, slots, declared settings, publications, subscriptions and every difference from the schema's `cluster` block (`drift`). Without `pg_monitor` the role sees only its own sessions; the result then has `visible: false` and reports no standby as missing. No address is in it.

## The `Orm` class

`db.orm` offers every model operation by model name, for code that has no generated types. The arguments are the same objects, with `select` in addition:

```ts
await db.orm.findMany("Note", { select: { id: true }, orderBy: { id: "asc" } });
await db.orm.reach("User", "following", [ann.id], { hops: 1 });
```

It also runs raw SQL. Parameters are wire values (`$1`, `$2`, …), built with `rt.encode(type, value)`; result values are decoded as the model API decodes them.

```ts
queryRaw(sql: string, params?: Value[]): Promise<{ columns: string[]; rows: unknown[][] }>;
readRaw(sql: string, params?: Value[]): Promise<{ columns: string[]; rows: unknown[][] }>;
executeRaw(sql: string, params?: Value[]): Promise<number>;
```

| Method | Runs | Routed to a standby |
| --- | --- | --- |
| `queryRaw` | one statement, no transaction of its own | no |
| `readRaw` | one statement in a transaction that is then discarded | yes |
| `executeRaw` | one statement in a transaction that commits; returns the affected row count | no |

## Redis key-value client

A Redis datasource's module exports a `UnifiedDb` with one `kv.Store` per model, `redis` (the adapter), `lib` (the name of the function library, `udb_DATASOURCE`) and `close()`. It has no `transaction`, `read` or `as`.

Per model it generates the row interface, `…Create` (a whole row), `…Update` (every field but the key, optional), `…Where` and `…Unique`.

```ts
get(key: Key): Promise<Row | null>;
set(row: Create): Promise<void>;
create(row: Create): Promise<Row>;
update(key: Key, changes: Update): Promise<Row | null>;
findUnique(where: Unique): Promise<Row | null>;
findMany(query?: { where?: Where; take?: number; skip?: number; desc?: boolean }): Promise<Row[]>;
findPage(query: { where?: Where; take: number; after?: string | null; desc?: boolean }): Promise<{ rows: Row[]; next: string | null }>;
count(query?: { where?: Where }): Promise<number>;
delete(key: Key): Promise<boolean>;
ttl(key: Key): Promise<number | null | undefined>;
expire(key: Key, seconds: number | null): Promise<boolean>;
```

| Method | Behaviour |
| --- | --- |
| `get` | The row with this key, or `null`. |
| `set` | Writes the whole row, replacing any row with its key, and starts the model's `@@ttl` anew. A field left out takes its default, or null. |
| `create` | Writes a new row and returns it with its defaults filled in. `Conflict` when its key or a unique value is taken. |
| `update` | Changes the fields given and returns the row; `null` when there is none. The key is not changed. |
| `findUnique` | The one row with this key or unique value, or `null`. |
| `findMany` | The rows that pass every condition, in the order of the index that answers them (`desc: true` for the other way), at most `take`. |
| `findPage` | One page and the cursor of the next, on a model with `@@paging(cursor)`. |
| `count` | How many rows pass every condition. |
| `delete` | Removes the row, and what its relations say goes with it. `false` when there was none. |
| `ttl` | Seconds until the row is removed; `null` when it stays; `undefined` when there is no row. |
| `expire` | Removes the row after `seconds` (a whole number, 1 or more), or keeps it for good with `null`. `false` when there is no row. |

A key of one field is its value. A key of several fields is an object of them:

```ts
await tasks.task.set({ id: "task-1", kind: "email", status: "queued", payload: { to: "zed@example.com" }, attempts: 0 });
const queued = await tasks.task.get("task-1");
await db.member.get({ teamId: 1, userId: "u1" });
```

Every call is one `FCALL`, so a reader sees the old row or the new one, with its unique values and index entries, never a mix.

### Conditions and paging

A condition is a value (equality) or `{ equals, not, lt, lte, gt, gte }`. The `…Where` type lists the fields that can be compared: `Bool`, `Int`, `Text`, `Varchar`, `Uuid`, `Timestamp`, `Date`, `Time` and enum fields. Whether a key, a unique value or an index answers a query is decided by the server, which refuses one that none answers (`Invalid`, `no key, unique value or index answers this query`) instead of walking every row.

```ts
await db.visit.findMany({ where: { customerId: 7, at: { gte: 5n, lt: 9n } }, take: 2, desc: true });

const first = await db.visit.findPage({ where: { customerId: 7 }, take: 2 });
const rest = await db.visit.findPage({ where: { customerId: 7 }, take: 2, after: first.next });
```

- `take` is a whole number, 1 or more.
- `skip` needs `@@paging(offset)` on the model and a `take`; `skip + take` is at most the model's `max`. Skipped rows are read and thrown away each time.
- `findPage` needs `@@paging(cursor)`. `next` is `null` at the end. The cursor is the index entry the page stopped at, so rows written or removed between two pages neither repeat nor hide a row that stayed. It belongs to its `where` and `desc`; used with another query it is `Invalid`.

### Client-side checks

Before anything is sent, the client refuses as `Invalid`: a field the model does not have, a value of the wrong type, a value that is not one of an enum's, a null key, and, in `set` and `create`, a missing required field that has no default.

### Routines

A function or procedure over Redis models is an export, like a PostgreSQL one, and is one function call on the server:

```ts
import { createClient, forget, mark, visits } from "./unified_db_cache.ts";

const count = await visits(db, { customerId: 7 }); // Promise<bigint | null>
await forget(db, { customerId: 7 });
await mark(db, { customerId: 7, note: "seen" });    // a loop with `chunk`
```

A procedure whose loop has `chunk` is repeated by the client, one call per chunk, until the rows are done. Each call is alone and whole; the calls together are not.

## Errors

Every failure the runtime raises is a `UnifiedDbError`:

```ts
export class UnifiedDbError extends Error {
  readonly code: string;
  readonly requestId?: string;
  readonly retryAfterMs?: number;
}
```

`message` is `CODE: text`.

| Code | Raised when |
| --- | --- |
| `Invalid` | An argument is wrong: unknown model, field, option or operator; a value of the wrong type; a call that is not allowed where it is made. Nothing was sent. On Redis, also a refusal of the library. |
| `NotFound` | `update`, `delete`, `patchJson`, or a nested `connect`, `disconnect` or `delete` names a record that does not exist. |
| `Constraint` | PostgreSQL refused a statement with an SQLSTATE of class `23` (unique, foreign key, not null, check). On Redis, a relation refused the write. |
| `Conflict` | SQLSTATE `40001` or `40P01`: a serialization failure or a deadlock. On Redis, a key or unique value is taken. |
| `Validation` | Any other SQLSTATE, including a routine's `raise` and a permission the database denies. Also a rule the client checks inside `as`. |
| `Transport` | The driver failed without an SQLSTATE, a Redis command failed for a reason that is not the library's, or an action's queued Redis writes could not all be made. |
| `CommitUnknown` | The connection failed while a commit was sent. `requestId` is set. |
| `Protocol` | A reply could not be read. |
| `Configuration` | A Redis connection is missing for an action or a drain, or the Redis server has no function library: run `udb push`. |
| `ResourceLimit` | A graph traversal asked for more than 8 hops. |
| `Busy`, `Range`, `Raised` | Refusals of the Redis function library: a push is rebuilding indexes, an integer out of exact range or a division by zero in a routine, a routine's `raise`. |

A PostgreSQL error keeps the server's message with the SQLSTATE appended:

```ts
try {
  await restock(db, { productId: 1, amount: 0 });
} catch (error) {
  // message: "Validation: restock amount must be positive (SQLSTATE …)"
  const text = /^\w+: (.*) \(SQLSTATE \w+\)$/s.exec((error as Error).message)?.[1];
  // text: "restock amount must be positive"
}
```

Two failures are a plain `Error`, not a `UnifiedDbError`: the runtime loading on a JavaScript engine without `JSON.rawJSON`, and a generated file whose schema model version the runtime does not read.

## Limits

- One connection per adapter and one operation at a time. There is no pool and no reconnect.
- A cursor pages by primary key only. `groupBy` has no `HAVING`.
- `createMany` sends one `INSERT` per record.
- When an include tree cannot be read in one statement, related rows of all parents are read and then sliced per parent in memory.
- A JSON number with a fraction is read as a double.
- The typed model methods do not declare `select`.
