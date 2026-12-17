# Generated clients

`udb generate` writes a typed TypeScript, Go or Rust client into your project, together with the runtime it runs on. Nothing is installed: the generated file is rewritten on every run, and the runtime and adapter files are written once and then belong to the project.

This page covers what the clients share. The TypeScript and Go clients each have a reference page with one entry per method: its signature, options, return value, errors, the SQL it sends and an example: [TypeScript](/docs/clients/typescript) and [Go](/docs/clients/go). The [Rust client](/docs/clients/rust) has a page of its own. The examples below are in TypeScript and Go; the Rust page has the same ones in Rust.

## API index

The same operation in the TypeScript and Go clients. A dash means the client has no such entry.

| Operation | TypeScript | Go |
| --- | --- | --- |
| Open a PostgreSQL client | [`createClient`](/docs/clients/typescript#createclient-postgresql) | [`New`](/docs/clients/go#new) |
| Open a Redis client | [`createClient`](/docs/clients/typescript#createclient-redis) | [`New`](/docs/clients/go#new-redis) |
| Open every datasource together | [`createClient`](/docs/clients/typescript#createclient-several-datasources) | — |
| Rows by condition | [`findMany`](/docs/clients/typescript#findmany) | [`FindMany`](/docs/clients/go#findmany) |
| First row | [`findFirst`](/docs/clients/typescript#findfirst) | [`FindFirst`](/docs/clients/go#findfirst) |
| One row by unique key | [`findUnique`](/docs/clients/typescript#findunique) | — (use `FindFirst`) |
| Count | [`count`](/docs/clients/typescript#count) | [`Count`](/docs/clients/go#count) |
| Aggregates | [`aggregate`](/docs/clients/typescript#aggregate), [`groupBy`](/docs/clients/typescript#groupby) | — |
| Insert | [`create`](/docs/clients/typescript#create), [`createMany`](/docs/clients/typescript#createmany) | [`Create`](/docs/clients/go#create) |
| Update | [`update`](/docs/clients/typescript#update), [`updateMany`](/docs/clients/typescript#updatemany) | [`Update`](/docs/clients/go#update) |
| Insert or update | [`upsert`](/docs/clients/typescript#upsert) | — |
| Delete | [`delete`](/docs/clients/typescript#delete), [`deleteMany`](/docs/clients/typescript#deletemany) | [`Delete`](/docs/clients/go#delete) |
| Conditions | [`where`](/docs/clients/typescript#conditions-where) | [`Cond`](/docs/clients/go#cond), [`Col[T]`](/docs/clients/go#colt), [`TextCol`](/docs/clients/go#textcol) |
| Relations | [`include`](/docs/clients/typescript#include), [nested writes](/docs/clients/typescript#nested-writes) | [`Load…`](/docs/clients/go#loadmodelfield), [`Where…`](/docs/clients/go#wheremodelfield) |
| Full-text search | [`search`](/docs/clients/typescript#search) | [`Search`](/docs/clients/go#search) |
| Vector similarity | [`nearest`](/docs/clients/typescript#nearest) | [`Nearest`](/docs/clients/go#nearest) |
| JSON patch | [`patchJson`](/docs/clients/typescript#patchjson) | — |
| Graph reach | [`reach.FIELD`](/docs/clients/typescript#reachfield), [`traverse`](/docs/clients/typescript#traverse) | [`Reach…`](/docs/clients/go#reachmodelfield) |
| Transaction | [`transaction`](/docs/clients/typescript#transaction) | [`Tx`](/docs/clients/go#tx) |
| Read-only transaction | [`read`](/docs/clients/typescript#read) | [`Read`](/docs/clients/go#read) |
| Run as an auth identity | [`as`](/docs/clients/typescript#as) | [`As`](/docs/clients/go#as), [`AsRead`](/docs/clients/go#asread) |
| Functions, procedures | [functions](/docs/clients/typescript#functions), [procedures](/docs/clients/typescript#procedures) | [functions](/docs/clients/go#functions), [procedures](/docs/clients/go#procedures) |
| Actions | [actions](/docs/clients/typescript#actions) | [actions](/docs/clients/go#actions) |
| Make queued Redis writes | [`orm.drain`](/docs/clients/typescript#ormdrain) | [`Drain`](/docs/clients/go#drain) |
| Raw SQL | [`orm.queryRaw`](/docs/clients/typescript#ormqueryraw), [`readRaw`](/docs/clients/typescript#ormreadraw), [`executeRaw`](/docs/clients/typescript#ormexecuteraw) | [`Raw`](/docs/clients/go#raw) conditions |
| Tenants | `tenant` option of [`createClient`](/docs/clients/typescript#createclient-postgresql) | [`InTenant`](/docs/clients/go#intenant) |
| Shards | [`shard`](/docs/clients/typescript#shard) | [`Shard`](/docs/clients/go#shard) |
| Read routing | `standbys` option, [`orm.routed`](/docs/clients/typescript#ormrouted) | [`Route`](/docs/clients/go#route), [`Routed`](/docs/clients/go#routed) |
| Cluster status | [`cluster.status`](/docs/clients/typescript#clusterstatus) | [`Cluster`](/docs/clients/go#cluster) |
| Errors | [`UnifiedDbError`](/docs/clients/typescript#unifieddberror) | [`SQLState`](/docs/clients/go#sqlstate), [`ActionError`](/docs/clients/go#actionerror) |
| Redis: read a row | [`get`](/docs/clients/typescript#get), [`findUnique`](/docs/clients/typescript#findunique-redis) | [`Get`](/docs/clients/go#get) |
| Redis: write a row | [`set`](/docs/clients/typescript#set), [`create`](/docs/clients/typescript#create-redis), [`update`](/docs/clients/typescript#update-redis) | [`Set`](/docs/clients/go#set), [`Create`](/docs/clients/go#create-redis), [`Update`](/docs/clients/go#update-redis) |
| Redis: query | [`findMany`](/docs/clients/typescript#findmany-redis), [`findPage`](/docs/clients/typescript#findpage), [`count`](/docs/clients/typescript#count-redis) | [`Find`](/docs/clients/go#find), [`FindPage`](/docs/clients/go#findpage), [`Count`](/docs/clients/go#count-redis) |
| Redis: delete | [`delete`](/docs/clients/typescript#delete-redis) | [`Delete`](/docs/clients/go#delete-redis) |
| Redis: expiry | [`ttl`](/docs/clients/typescript#ttl), [`expire`](/docs/clients/typescript#expire) | [`Expire`](/docs/clients/go#expire) |

## Generator blocks

A client is asked for with a `generator` block in the schema file. `udb generate FILE` runs every block of the file; blocks of imported files are not run.

```udb
generator typescript {
  kind     "client"
  output   "./typescript"
  adapters "node-postgres, bun, node-redis"
}

generator go {
  kind        "client"
  output      "./go/store"
  package     "store"
  datasources "store"
}

generator rust {
  kind        "client"
  output      "./rust/db"
  package     "store_db"
  datasources "store, tasks"
}
```

Every value is a quoted string. A key set twice is an error.

| Key | Applies to | Meaning |
| --- | --- | --- |
| block name | all | Names the block. It is also the provider unless `provider` is set. |
| `provider` | all | `typescript`, `go` or `rust` for a client; `mermaid` or `drawio` for diagrams. Any other provider is refused by `udb generate`. |
| `output` | all | Required. A directory, relative to the schema file. |
| `kind` | all | `"client"` or `"diagram"`. Optional; when set, the provider must be one of that kind. |
| `datasources` | clients | Comma-separated datasource names the client holds. Default: every datasource of the schema. A diagram generator refuses this key. |
| `package` | `go`, `rust` | The Go package name, or the Rust crate name. Default `db`. |
| `adapters` | `typescript` | Comma-separated adapter names to write: `node-postgres`, `bun`, `postgres-js`, `node-redis`. An unknown name is refused. |
| `diagrams` | diagrams | Which diagrams to draw. |

Other keys are kept as options and not checked.

When `adapters` is absent, the TypeScript generator writes `node-postgres`, `bun` and `postgres-js` if the client holds a PostgreSQL datasource, and `node-redis` if it holds a Redis one. When `adapters` is set, exactly the adapters it names are written.

A Go client holds exactly one datasource. With several datasources in the schema, name one with `datasources`, or `udb generate` stops with `the go client holds one datasource; name it with datasources "NAME"`.

A Rust client is one crate with a module per datasource it names; it holds several.

A Go client can also be written without a block:

```sh
udb generate schema.udb --out ./db --package store
udb generate schema.udb --out ./cache --package cache --datasource cache
```

`--out` writes only a Go client into that directory. `--package` defaults to `db`. Without `--out`, a schema with no generator block is an error.

## Files written

For the `examples/store` schema (two PostgreSQL datasources, `store` and `identity`, and one Redis datasource, `tasks`) `udb generate` writes:

```text
typescript/unified_db_store.ts       generated, PostgreSQL client of `store`
typescript/unified_db_identity.ts    generated, PostgreSQL client of `identity`
typescript/unified_db_tasks.ts       generated, key-value client of `tasks`
typescript/unified_db.ts             generated, opens the three together
typescript/runtime/values.ts         owned
typescript/runtime/orm.ts            owned
typescript/runtime/postgres.ts       owned
typescript/runtime/kv.ts             owned, only with a Redis datasource
typescript/adapters/node-postgres.ts owned
typescript/adapters/bun.ts           owned
typescript/adapters/node-redis.ts    owned
go/store/unified_db.go               generated
go/store/unified_db_runtime.go       owned
rust/db/src/lib.rs                   generated, names the modules
rust/db/src/store.rs                 generated, PostgreSQL client of `store`
rust/db/src/tasks.rs                 generated, key-value client of `tasks`
rust/db/Cargo.toml                   owned
rust/db/src/runtime.rs               owned
rust/db/src/runtime_kv.rs            owned, only with a Redis datasource
```

| Client | Generated on every run | Written once, then yours |
| --- | --- | --- |
| TypeScript, one datasource | `unified_db.ts` | `runtime/values.ts`, `runtime/orm.ts`, `runtime/postgres.ts`, `runtime/kv.ts` (Redis only), `adapters/NAME.ts` |
| TypeScript, several datasources | `unified_db_NAME.ts` per datasource, and `unified_db.ts`, which opens them together | the same |
| Go, PostgreSQL datasource | `unified_db.go` | `unified_db_runtime.go` (the SQL runtime) |
| Go, Redis datasource | `unified_db.go` | `unified_db_runtime.go` (the key-value runtime) |
| Rust | `src/lib.rs`, and `src/<datasource>.rs` per datasource | `Cargo.toml`, `src/runtime.rs` (PostgreSQL), `src/runtime_kv.rs` (Redis) |

The TypeScript runtime files `values.ts`, `orm.ts` and `postgres.ts` are written for every TypeScript client, including one that holds only a Redis datasource.

### Generated files

A generated file starts with a `// @generated` line. `udb generate` replaces a file only when its first line carries that marker. If a target exists without it, the command stops with `exists and was not generated; refusing to replace it`, and it checks every target before writing any. Go files are passed through `gofmt -w` when `gofmt` is installed, and Rust modules through `rustfmt` when it is.

A generated TypeScript file holds:

- `SCHEMA`: the schema model as JSON text, with a `version`.
- A type per enum, an interface per declared `type` and per model, and the input types of each model.
- The `UnifiedDb` class, `createClient`, and one exported function per function, procedure and action.

A generated Go file holds the model structs, their inputs and column sets, the `DB` type, `New`, and one method per relation, traversal field, function, procedure and action. It holds no copy of the schema model.

### What is not in a generated file

- **Connection URLs.** Neither a URL nor the name of the environment variable a datasource reads it from is written. The embedded datasource entry holds its name, provider, versions and `rules` setting. The program opens the connection and passes it in.
- **Generator blocks and routine bodies.** Routines are compiled into the database by `udb push`; the client holds only the call.
- **Cluster addresses.** A datasource with a `cluster` block embeds one read-only status statement and the standby names and lag bounds. No host or address.

### Owned files and upgrades

Each owned file starts with two comment lines:

```text
// udb:owned 9f3c189f0530d801 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
```

The value is a hash of the file body as written. In `Cargo.toml` the two lines are `#` comments.

| Command | Missing file | Unedited file | Edited file |
| --- | --- | --- | --- |
| `udb generate FILE` | written | kept | kept |
| `udb generate FILE --upgrade-runtime` | written | replaced with the current version | kept, and reported as `kept, edited since it was written` |
| `udb generate FILE --upgrade-runtime --yes` | written | replaced | replaced; your copy is kept beside it as `FILE.bak` |

`--yes` refuses to overwrite an existing `.bak` file. An owned path that is a symbolic link is refused.

The generated TypeScript file and the runtime files can come from different versions of `udb`, because only the first is rewritten on each run. The TypeScript runtime reads schema model version `1` and refuses any other when the client is constructed, with a message that names both versions and `udb generate --upgrade-runtime`.

## Regenerating

Run `udb generate` again after every schema change. It only writes files; it does not connect to a database. The tables, function libraries and routines the client calls exist only after `udb push` or a migration (see [the command line](/docs/cli)).

## Shared concepts

### One client per datasource

A client holds one datasource: one PostgreSQL database or one Redis server. Datasources are separate databases, and no transaction spans two of them.

::tabs client

::tab TypeScript

```ts
import { createClient as redis } from "redis";
import { nodePostgres } from "./adapters/node-postgres.ts";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db.ts";

// One adapter per datasource, by the names the schema gives them.
const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(process.env.IDENTITY_DATABASE_URL!),
  store: nodePostgres(process.env.STORE_DATABASE_URL!),
  tasks: nodeRedis(await redis({ url: process.env.TASKS_REDIS_URL! }).connect()),
});
```

::tab Go

```go
import (
	"database/sql"

	"store-example/store"

	_ "github.com/jackc/pgx/v5/stdlib"
)

conn, err := sql.Open("pgx", os.Getenv("STORE_DATABASE_URL"))
if err != nil {
	log.Fatal(err)
}
defer conn.Close()
db := store.New(conn)
```

::end-tabs

A TypeScript client of several datasources is one module per datasource plus `unified_db.ts`. A Go program that needs several datasources generates one package per datasource, each from its own generator block. A Rust crate has one module per datasource: `store_db::store::Db` and `store_db::tasks::Db`.

### Model accessors

Each model of the datasource is a member of the client: `db.customer` in TypeScript (the model name with a lower-case first letter), `db.Customer` in Go. For a PostgreSQL datasource it reads and writes the model's table. For a Redis datasource it is a key-value store (below).

::tabs client

::tab TypeScript

```ts
await db.category.create({ data: { id: 1, name: "Hardware" } });
const roots = await db.category.findMany({
  where: { parentId: null },
  include: { children: { orderBy: { id: "asc" } } },
});
```

::tab Go

```go
_, err := db.Category.Create(ctx, store.CategoryCreate{Id: 1, Name: "Hardware"})
roots, err := db.Category.FindMany(ctx, store.Query{Where: store.CategoryCols.ParentId.IsNull()})
err = db.LoadCategoryChildren(ctx, roots)
```

::end-tabs

A model that another datasource publishes and this one subscribes to (a mirror) is read-only in every client: TypeScript types it without write methods and the runtime refuses a write; Go's `Create`, `Update` and `Delete` return an error.

### Transactions

Both clients run a transaction at `REPEATABLE READ`: committed when the callback finishes without an error, rolled back otherwise. Use the client the callback receives, not the outer one. A write conflict is reported, not retried.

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

They differ outside an explicit transaction. In TypeScript every write (`create`, `update`, nested writes, `upsert`, `createMany`, …) runs in a transaction of its own. In Go each `Table` method is one statement on the `Querier` the client was given.

### Read-only transactions

A read-only transaction reads one snapshot, and the server refuses any write in it with SQLSTATE `25006`. When the client has a standby to use, the transaction runs there; otherwise on the primary.

::tabs client

::tab TypeScript

```ts
const posts = await db.read((tx) => tx.post.findMany());
```

::tab Go

```go
err := db.Read(ctx, func(tx *store.DB) error {
	_, err := tx.Order.FindMany(ctx, store.Query{})
	return err
})
```

::end-tabs

In TypeScript the client passed to the callback also refuses every write, procedure and action before anything is sent. In Go the refusal is the server's.

### Running as an auth identity

When the schema declares roles, the client gets `as` (TypeScript) or `As` (Go). It runs the callback in one transaction as a role, with the schema's `auth` values set for that transaction only, so the rules of [access control](/docs/language/access) decide what the callback sees and changes. The program's own connection is not restricted outside it.

What is passed depends on the schema:

- With `auth { … }`: the role and the auth values.
- With `auth from Model { … }`: only the key of the row the request runs as. The role and the values are read from that row, in the same transaction and before the role takes effect. No row, or a role the schema does not declare, is refused.

::tabs client

::tab TypeScript

```ts
// examples/store declares `auth from Customer`, so only the key is passed.
const orders = await db.as({ userId: 1 }, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }));

// The same in a transaction that only reads.
const again = await db.as({ userId: 1 }, (tx) => tx.order.findMany(), { read: true });
```

::tab Go

```go
err := db.As(ctx, store.Auth{UserId: 1}, func(tx *store.DB) error {
	orders, err := tx.Order.FindMany(ctx, store.Query{OrderBy: []store.OrderBy{store.OrderCols.Id.Asc()}})
	_ = orders
	return err
})

// The same in a transaction that only reads.
err = db.AsRead(ctx, store.Auth{UserId: 1}, func(tx *store.DB) error {
	_, err := tx.Order.FindMany(ctx, store.Query{})
	return err
})
```

::end-tabs

Who enforces the rules follows the datasource's `rules` setting:

| `rules` | Role switch (`SET LOCAL ROLE`) | Client applies the rules to each statement |
| --- | --- | --- |
| `"database"` (default) | yes | no |
| `"both"` | yes | yes |
| `"client"` | no | yes |

When the client applies the rules, a call it cannot check is refused inside `as`: raw SQL, functions, procedures, actions, graph traversal and (TypeScript) `search` and `patchJson`.

In the read-only form with `auth from Model`, the row is read on the primary first, in a transaction of its own: on a standby a role just taken away would still apply for as long as the standby is behind.

`as` must be called on the client itself, not inside a transaction.

### Functions, procedures and actions

Each `function`, `procedure` and action of the schema becomes a typed call. Triggers are run by the database and get none. See [functions](/docs/language/functions).

::tabs client

::tab TypeScript

```ts
import { createClient, orderTotal, ordersOf, payOrder, restock } from "./unified_db_store.ts";

const total = await orderTotal(db, { orderId: 100 }); // bigint | null
await restock(db, { productId: 1, amount: 50 });
await payOrder(db, { orderId: 100 });
const orders = await ordersOf(db, { customerId: 1 }); // an action that returns rows
```

::tab Go

```go
total, err := db.OrderTotal(ctx, 100) // *int64, nil when the function returns null
err = db.Restock(ctx, 1, 50)
err = db.PayOrder(ctx, 100)
orders, err := db.OrdersOf(ctx, 1) // an action that returns rows
```

::end-tabs

TypeScript exports one function per routine, called with the client first and the arguments by name. Go adds one method per routine with positional parameters. Arguments always travel as parameters, never inside the statement.

An action runs in one PostgreSQL transaction. An action that writes a Redis model does not write Redis inside that transaction: the write is a row of the outbox table, committed with everything else, and made after the commit (see [the outbox](/docs/language/outbox)). Such an action:

- needs a Redis connection: the `redis` option of `createClient` in TypeScript, a `Redis` argument in Go;
- cannot run inside a transaction or `as`;
- reports a Redis write that could not be made as an error that says PostgreSQL is committed and the write is still queued. The next drain (`db.orm.drain()` in TypeScript, `db.Drain(ctx, redis)` in Go) makes it.

### Relations and includes

A relation field of the schema is read differently in the two clients.

- **TypeScript** reads relations inside the query with `include`, to any depth, each level with its own `where`, `orderBy`, `take` and `skip`. It also writes through relations with nested `create`, `connect`, `disconnect` and `delete`.
- **Go** leaves relation fields empty in every query. `db.LoadCustomerOrders(ctx, records)` fills one relation on a slice of records, with one query per 500 distinct keys. There are no nested writes.

Both can filter on related records: `where: { category: { is: { name: "Tools" } } }` in TypeScript, `store.WhereProductCategory(store.CategoryCols.Name.Eq("Tools"))` in Go.

### Graph edges

A traversal field such as `following Customer[] @edge(Follows.followee)` becomes a typed reach call: the records within a number of steps of a record, nearest first, never the start record itself when both ends of the edge are one model.

::tabs client

::tab TypeScript

```ts
const reached = await db.customer.reach.following([1], { hops: 2 });
```

::tab Go

```go
reached, err := db.ReachCustomerFollowing(ctx, 1, 2)
```

::end-tabs

`hops` is at most 8. An edge between two different models is walked one step only: `hops` is 0 or 1. An edge model is also a table, read and written like any other model.

### Paging

- **PostgreSQL, TypeScript:** `take`, `skip`, and `cursor` (primary-key values to start at, inclusive; needs ordering by the primary key).
- **PostgreSQL, Go:** `Limit` and `Offset` on `Query`. There is no cursor option; page with a condition on the key.
- **Redis:** what a model may use is declared with `@@paging` (see [paging](/docs/language/paging)). `@@paging(offset)` allows `skip`; `@@paging(cursor)` allows `findPage` / `FindPage`, which returns a page and an opaque cursor for the next one.

A Redis procedure whose loop has `chunk` is one server call per chunk of rows. The generated call repeats it until the rows are done. Each call runs alone and whole on the server; the calls together do not, so another client's writes may fall between two of them, and a failure leaves the earlier chunks made.

### Redis key-value models

A model of a `redis` datasource is one hash per row. Its accessor is a store: read and write a row by its key, query by a key, a unique value or an index, and set or clear a row's expiry. Every call is one `FCALL` of the function library `udb push` loads into the server; a server the schema was never pushed to answers with a `Configuration` error that says to run `udb push`. See [Redis](/docs/redis).

::tabs client

::tab TypeScript

```ts
await tasks.sessionCache.set({ token: "t-zed", customerId: 900 });
const session = await tasks.sessionCache.get("t-zed");
const left = await tasks.sessionCache.ttl("t-zed");
await tasks.rateLimit.expire("zed", null); // keep it for good
await tasks.rateLimit.delete("zed");
```

::tab Go

```go
err := db.Session.Set(ctx, cache.SessionInput{Token: "abc", CustomerId: 7, Tier: cache.Tiergold})
row, err := db.Session.Get(ctx, "abc") // nil when there is none
kept, err := db.Session.Expire(ctx, "abc", 0) // 0: keep it for good
gone, err := db.Session.Delete(ctx, "abc")
```

::end-tabs

Both clients store the same text for a value, so a row one writes the other reads.

### Read routing to replicas

A datasource whose `cluster` block has a standby with a `url`, or a `reader`, lets the client read from it (see [cluster](/docs/language/cluster)). The program hands over one connection per name.

::tabs client

::tab TypeScript

```ts
const db = await createClient(nodePostgres(process.env.DATABASE_URL!), {
  standbys: { eu: nodePostgres(process.env.DATABASE_EU_URL!) },
});
db.orm.routed; // { target: "standby", standby: "eu" }
```

::tab Go

```go
db := store.New(primary) // a *sql.DB
err := db.Route(ctx, store.Standbys{Eu: eu})
db.Routed() // Route{Target, Standby, Pinned}
```

::end-tabs

Rules every client follows:

- At connect the client asks each connection `pg_is_in_recovery()`. The first must be the primary and each standby a standby, or the client is refused.
- A client never reads from a standby anything older than its own last write. After a write it takes the primary's position and uses a standby only once it has replayed up to it.
- Otherwise a standby must have replayed the position the primary had `lag` ago (5 seconds when the block sets none). That is checked at most once a second per standby, so a read may be up to one second staler than the bound.
- A single read that fails on a standby is retried once on the primary: in Go after any error, in TypeScript after a `Conflict` or `Transport` error (the standby cancelled the query to replay, or is gone). A read-only transaction is not retried: its callback would run twice.
- Writes, procedures, actions, everything inside a transaction or `as`, and reads of a `@@storage(MemoryOnly)` model stay on the primary.
- A `function` proven to only read may run on a standby. Any other function stays on the primary.

Which reads are routed differs: TypeScript routes every model read outside a transaction; Go routes `FindMany`, `FindFirst` and `Count`.

### Errors

- **TypeScript** throws `UnifiedDbError` with a `code`: `Invalid` and `NotFound` from the client, `Constraint`, `Conflict` and `Validation` from PostgreSQL (with the SQLSTATE in the message), `Transport`, `Protocol`, `Configuration`, `CommitUnknown`, and the codes of the Redis library.
- **Go** returns `error`. A PostgreSQL error is the driver's own, and `SQLState(err)` reads its SQLSTATE. A Redis library refusal is an `*Error` with a `Code`. A queued Redis write that could not be made is an `*ActionError`.

## Feature table

The Rust client's column is on [its own page](/docs/clients/rust), with what it does not build. In short it offers what the Go client does, except rules applied by the client and `Shard`, and adds `find_one`, cursor paging (`find_page`), batches (`create_many`), `ttl` on Redis rows and several datasources in one crate.

| Feature | TypeScript | Go |
| --- | --- | --- |
| Datasources per client | one module each, opened together by `unified_db.ts` | one per generated package |
| PostgreSQL driver | adapters for `pg`, Bun's `SQL`, `postgres` | any `database/sql` driver; tested with pgx and lib/pq |
| Redis driver | adapter for `redis` (node-redis) | a one-method `Redis` interface the program implements |
| Connection | one connection per adapter, one operation at a time | whatever `*sql.DB`, `*sql.Conn` or `*sql.Tx` is passed |
| Read by condition | `findMany`, `findFirst`, `findUnique` | `FindMany`, `FindFirst` |
| Create | `create`, `createMany`, nested writes | `Create` |
| Update | `update`, `updateMany`, `upsert` | `Update` (by condition, returns the rows) |
| Delete | `delete`, `deleteMany` | `Delete` (by condition, returns the count) |
| Count | `count` | `Count` |
| Aggregates | `aggregate`, `groupBy` | not built |
| Relations | `include` in the query, nested writes | `Load…` methods after the query |
| Relation conditions | `some`, `every`, `none`, `is`, `isNot` | `Where…` functions, with `Not` |
| Raw SQL | `db.orm.queryRaw`, `readRaw`, `executeRaw` | `Raw` conditions; use the `*sql.DB` for statements |
| Full-text search | `search` | `Search` |
| Vector similarity | `nearest` | `Nearest` |
| JSON patch | `patchJson` | not built |
| Graph | `reach.FIELD`, `traverse` on an edge model | `Reach…` methods |
| Transactions | `transaction` | `Tx` (a savepoint when nested) |
| Read-only transactions | `read`, `as(…, { read: true })` | `Read`, `AsRead` |
| Run as a role | `as` | `As` |
| Functions, procedures | exported functions | methods |
| Actions | exported functions; `db.orm.drain()` | methods; `Drain` |
| Read routing | `standbys` / `reader` options | `Route`, `Routed` |
| Cluster status | `db.cluster.status()` | `db.Cluster(ctx)` |
| Tenants | `tenant` option of `createClient` | `InTenant` |
| Shards | `db.shard(value)`, `strictShards` | `db.Shard(value)` |
| Client-side defaults | fills `uuid()`, `now()` and literal defaults before sending | leaves every default to the database |
| Redis: read and write a row | `get`, `set`, `create`, `update`, `delete` | `Get`, `Set`, `Create`, `Update`, `Delete` |
| Redis: query | `findUnique`, `findMany`, `findPage`, `count` | `Find`, `FindPage`, `Count` |
| Redis: expiry | `ttl`, `expire` | `Expire` only |
| Redis: column types | no restriction in the generator | `Bool`, `Int`, `Float`, `Text`, `Varchar`, enums, `Uuid`, `Timestamp`, `Bytes`, `Json` and lists of these |
| `File` fields | value stays in wire form; refused on PostgreSQL | refused by the generator |

## Type mapping

| UDB type | TypeScript, read | TypeScript, written | Go, PostgreSQL | Go, Redis |
| --- | --- | --- | --- | --- |
| `Bool` | `boolean` | `boolean` | `bool` | `bool` |
| `Int` | `bigint` | `bigint \| number` | `int64` | `int64` |
| `Float` | `number` | `number` | `float64` | `float64` |
| `Text`, `Varchar(n)` | `string` | `string` | `string` | `string` |
| `Uuid` | `string` | `string` | `string` | `string` |
| `Decimal(p, s)` | `{ coefficient: bigint; scale: number }` | the same | `Decimal` (a string) | not built |
| `Bytes` | `Uint8Array` | `Uint8Array` | `[]byte` | `[]byte` |
| `Timestamp`, `Timestamp(p)` | `bigint` microseconds | `bigint \| Date` | `time.Time` | `time.Time` |
| `Date` | `number` of days | `number` | `time.Time` | not built |
| `Time`, `Time(p)` | `bigint` microseconds | `bigint \| number` | `TimeOfDay` (a string) | not built |
| `Interval` | `{ months: number; micros: bigint }` | the same | `Interval` (a string) | not built |
| `Json` | any JSON value | any JSON value | `json.RawMessage` | `json.RawMessage` |
| an enum | a union of its values | the same | a named `string` type with constants | the same |
| a declared `type` | an interface | the same | a struct, stored as JSON | not built |
| `T[]` | `T[]` | `T[]` | `[]T` | `[]T` |
| `Vector(n)` | `number[]` | `number[]` | `Vector` (`[]float32`) | not built |

Details and nullability are on each client's page; the Rust types are in [its table](/docs/clients/rust#value-types).
