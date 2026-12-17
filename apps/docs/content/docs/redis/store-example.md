# Store example

The Redis parts of the store example, end to end: the `tasks` datasource and its four models, the push, the calls from TypeScript and Go, the two actions that write a session after PostgreSQL commits, and what `udb stats` and the Studio show.

The example is in `examples/store`. It runs on three servers: PostgreSQL 17 (`identity`), PostgreSQL 19 with pgvector (`store`) and Redis 8 (`tasks`). This page covers `tasks` and the places where `store` reaches it.

## The files

| File | What it holds for Redis |
| --- | --- |
| `sources.udb` | The `tasks` datasource. |
| `tasks.udb` | `Task`, `SessionCache`, `ProductCache` and `RateLimit`. |
| `logic.udb` | `signIn` and `signOut`, actions of `store` that write `SessionCache`. |
| `schema.udb` | The generators; `adapters "node-postgres, bun, node-redis"` writes the node-redis adapter. |
| `typescript/unified_db_tasks.ts` | The generated key-value client of `tasks`. |
| `typescript/unified_db.ts` | `createClient({ identity, store, tasks })`, which opens the three together. |
| `typescript/sources.ts` | The program that uses all three. |
| `expected-sources.txt` | What it prints. |

## Declaring

The datasource:

```udb
datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}
```

The models, from `tasks.udb`:

```udb
// A background job, kept until a worker deletes it.
model Task in tasks {
  id       Text       @id
  kind     TaskKind
  status   TaskStatus
  payload  Json
  attempts Int
  runAt    Timestamp?

  @@map("task")
}

// A signed-in session, gone half an hour after it was last written.
model SessionCache in tasks {
  token      Text @id
  customerId Int

  @@map("session")
  @@ttl(1800)
}

// A product as last shown, rebuilt from the store after five minutes.
model ProductCache in tasks {
  productId Int    @id
  name      Text
  price     Int
  tags      Text[]

  @@map("product")
  @@ttl(300)
}

// Requests counted per client, per minute.
model RateLimit in tasks {
  client Text @id
  hits   Int

  @@map("rate")
  @@ttl(60)
}
```

Each row is one hash: `task:task-1`, `session:t-zed`, `product:1`, `rate:zed`. None of the four has a `@unique` or an `@@index`, so every row is found by its key and no helper key is made. `Task` stays until deleted; the other three expire 1800, 300 and 60 seconds after their last write.

```text
$ udb validate examples/store/schema.udb
-- datasource store
examples/store/schema.udb: valid for PostgreSQL, 12 tables
-- datasource identity
examples/store/schema.udb: valid for PostgreSQL, 2 tables
examples/store/schema.udb: datasource tasks: valid for Redis, 4 models stored as keys
```

## Pushing

Start a Redis 8 server and name it in the variable the datasource reads:

```sh
docker run -d --name udb-tasks -p 127.0.0.1:55462:6379 redis:8
export TASKS_REDIS_URL=redis://127.0.0.1:55462
```

`examples/store/run.sh` needs all three servers and runs `udb push schema.udb`, which pushes the two PostgreSQL datasources and then `tasks`. To push `tasks` alone:

```sh
udb push examples/store/schema.udb --datasource tasks
```

The first push loads the library and records the models:

```text
-- datasource tasks (redis)
applied 2 steps, removed 0 keys
```

After it the server holds:

- the function library `udb_tasks`, with a table of the four models and the functions `udb_tasks_get`, `udb_tasks_set` and the rest;
- the hash `udb:meta`: `format` is `1`, `models` is the four models by key prefix (`task`, `session`, `product`, `rate`);
- the list `udb:history` with one entry: the time, the two steps and the schema file's text.

A second push prints `already up to date` and writes nothing. The push output above is what the code prints for this plan; see [Push](/docs/redis/push) for every step.

The push of `store` also matters here: because `signIn` and `signOut` write a redis model, it creates the table `_udb_outbox` in the store database.

## Calling it

`udb generate schema.udb` writes the clients. The example's TypeScript generator covers every datasource. Its Go generator has `datasources "store"`, so the example's Go client is of PostgreSQL alone and its Go program does not touch Redis. To get a Go client of `tasks`, add a generator for it:

```udb
generator go {
  kind        "client"
  output      "./go/tasks"
  package     "tasks"
  datasources "tasks"
}
```

The Go code below is against the client that block generates. It is not part of the example's checked run; the TypeScript is `typescript/sources.ts`.

### Opening the client

::tabs client

::tab TypeScript

```ts
import { createClient as redis } from "redis";
import { nodePostgres } from "./adapters/node-postgres.ts";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db.ts";

// One adapter per datasource, by the names the schema gives them.
const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(env("IDENTITY_DATABASE_URL")),
  store: nodePostgres(env("STORE_DATABASE_URL")),
  tasks: nodeRedis(await redis({ url: env("TASKS_REDIS_URL") }).connect()),
});
```

::tab Go

```go
// conn implements tasks.Redis over the program's own driver:
//   Do(ctx context.Context, args ...string) (any, error)
// The runtime file's comment shows it for go-redis.
db := tasks.New(conn)
```

::end-tabs

The runtime and the adapters are written into the project once and are then the project's own code. The node-redis adapter is three functions over a connected client: `command`, `multi` and `close`.

### A session that expires

::tabs client

::tab TypeScript

```ts
await tasks.sessionCache.set({ token: "t-zed", customerId: 900 });
show("session", (await tasks.sessionCache.get("t-zed"))?.customerId);
const left = await tasks.sessionCache.ttl("t-zed");
show("session expires", typeof left === "number" && left > 0 && left <= 1800);
```

::tab Go

```go
err := db.SessionCache.Set(ctx, tasks.SessionCacheInput{Token: "t-zed", CustomerId: 900})
session, err := db.SessionCache.Get(ctx, "t-zed") // nil when there is none
// The Go client has no Ttl: it cannot read the time a row has left.
```

::end-tabs

```text
session: 900
session expires: true
```

`set` is one call, `FCALL udb_tasks_set 0 SessionCache {"f":["token","customerId"],"rand":"…"} {"Text":"t-zed"} {"Int":900}`. On the server it writes the hash `session:t-zed` with the fields `token` = `{"Text":"t-zed"}` and `customerId` = `{"Int":900}`, and sets `EXPIRE session:t-zed 1800`.

### A task, replaced as a whole

::tabs client

::tab TypeScript

```ts
await tasks.task.set({ id: "task-1", kind: "email", status: "queued", payload: { to: account.email }, attempts: 0 });
const queued = await tasks.task.get("task-1");
show("task", queued?.kind, queued?.status, (queued?.payload as { to: string }).to);
await tasks.task.set({ id: "task-1", kind: "email", status: "done", payload: { to: account.email }, attempts: 1 });
show("task after work", (await tasks.task.get("task-1"))?.status, (await tasks.task.ttl("task-1")) === null ? "kept" : "expires");
show("unknown task kind refused", await refused(tasks.task.set({ id: "task-2", kind: "fax" as never, status: "queued", payload: null, attempts: 0 })));
```

::tab Go

```go
err := db.Task.Set(ctx, tasks.TaskInput{
	Id: "task-1", Kind: tasks.TaskKindemail, Status: tasks.TaskStatusqueued,
	Payload: json.RawMessage(`{"to":"zed@example.com"}`), Attempts: 0,
})
queued, err := db.Task.Get(ctx, "task-1")
// Change two fields and keep the rest: one call.
f := tasks.TaskFields
done, err := db.Task.Update(ctx, "task-1", f.Status.Set(tasks.TaskStatusdone), f.Attempts.Set(1))
```

::end-tabs

```text
task: email, queued, zed@example.com
task after work: done, kept
unknown task kind refused: true
```

`set` writes the whole row; a field left out takes its default, or null. `Task` has no `@@ttl`, so `ttl` answers null. The value `fax` is not one of `TaskKind`'s: the TypeScript client refuses it before sending, and the library would refuse it too. `update` changes the fields given and keeps the others; the TypeScript client has it as `tasks.task.update("task-1", { status: "done", attempts: 1 })`.

### A cached product and a counter

::tabs client

::tab TypeScript

```ts
await tasks.productCache.set({ productId: 1, name: "Steel bolt M6", price: 25, tags: ["m6", "steel"] });
const cached = await tasks.productCache.get(1);
show("product cache", cached?.name, cached?.price, cached?.tags.join("+"));
await tasks.rateLimit.set({ client: "zed", hits: 1 });
await tasks.rateLimit.set({ client: "zed", hits: ((await tasks.rateLimit.get("zed"))?.hits ?? 0n) + 1n });
show("rate", (await tasks.rateLimit.get("zed"))?.hits);
await tasks.rateLimit.expire("zed", null);
show("rate kept for good", (await tasks.rateLimit.ttl("zed")) === null);
show("rate deleted", await tasks.rateLimit.delete("zed"), await tasks.rateLimit.get("zed"));
```

::tab Go

```go
err := db.ProductCache.Set(ctx, tasks.ProductCacheInput{ProductId: 1, Name: "Steel bolt M6", Price: 25, Tags: []string{"m6", "steel"}})
cached, err := db.ProductCache.Get(ctx, 1)

err = db.RateLimit.Set(ctx, tasks.RateLimitInput{Client: "zed", Hits: 1})
kept, err := db.RateLimit.Expire(ctx, "zed", 0) // 0: keep it for good
gone, err := db.RateLimit.Delete(ctx, "zed")    // false when there was none
```

::end-tabs

```text
product cache: Steel bolt M6, 25, m6+steel
rate: 2
rate kept for good: true
rate deleted: true, null
```

An `Int` reads back as a `bigint` in TypeScript and an `int64` in Go. The list is stored as `{"Array":[{"Text":"m6"},{"Text":"steel"}]}`.

The counter is read and then written: two calls, not one. Two clients doing it at once can lose a count. That is fine for a demonstration and is said in [Semantics](/docs/redis/semantics).

### An action: the store, then Redis

`signIn` reads the customer in `store` and queues the session; `signOut` queues its removal. From `logic.udb`:

```udb
@action
fn signIn(customerId: Int, token: Text): Customer {
  let customer = findOne(Customer, { id: customerId })
  if (customer == null) {
    raise("no such customer")
  }
  afterCommit(() => set(SessionCache, { token: token, customerId: customer.id }))
  return customer
}

@action(in: store)
fn signOut(token: Text) {
  afterCommit(() => delete(SessionCache, { token: token }))
}
```

::tabs client

::tab TypeScript

```ts
import { signIn, signOut } from "./unified_db_store.ts";

const signedIn = await signIn(store, { customerId: 900, token: "t-zed-2" });
show("signed in", signedIn?.name, (await tasks.sessionCache.get("t-zed-2"))?.customerId);
await signOut(store, { token: "t-zed-2" });
show("signed out", await tasks.sessionCache.get("t-zed-2"));
show("unknown customer refused", await refused(signIn(store, { customerId: 901, token: "t-nobody" })), await tasks.sessionCache.get("t-nobody"));
```

::tab Go

```go
// db is the generated client of `store` (examples/store/go/store), over a *sql.DB.
// redis implements store.Redis: the action's queued writes are made through it.
customer, err := db.SignIn(ctx, redis, 900, "t-zed-2")
err = db.SignOut(ctx, redis, "t-zed-2")
```

::end-tabs

```text
signed in: Zed, 900
signed out: null
unknown customer refused: true, null
```

What happens in one `signIn` call:

1. `BEGIN; SELECT public."signIn"($1, $2); COMMIT` in the store database. The function reads the customer and inserts one row into `_udb_outbox`: the model, the key and the values as their stored text, with a version from the clock.
2. After the commit the client drains the outbox: `FCALL udb_tasks_apply 0 SessionCache {"op":"set","v":"…","f":["token","customerId"]} {"Text":"t-zed-2"} {"Int":900}`, then a `DELETE` of the outbox row.
3. The library writes `session:t-zed-2` with the field `@v` holding the version, and starts its 1800 seconds.

An unknown customer raises inside the transaction, so nothing is queued and no session appears. The two databases are not one transaction; what that means when Redis is down is in [Semantics](/docs/redis/semantics). In TypeScript the store client reaches Redis because `createClient` passes it the `tasks` adapter; in Go the program passes a `Redis` to each action. The example's Go program (`go/main.go`) does not call these two actions.

Check the queue at any time:

```sh
udb outbox status examples/store/schema.udb
udb outbox drain examples/store/schema.udb
```

## Statistics

`udb stats` reads the server's `INFO` once and prints what it reports about itself:

```sh
udb stats examples/store/schema.udb --datasource tasks
```

```text
datasource tasks
  server            Redis 8.0.2 (master)
  uptime            1d 2h
  memory            1.0 MiB used, 2.0 MiB peak, no limit
  clients           3 connected, 1 blocked
  commands          7 per second, 1200 in all
  key hit ratio     75.0%
  keys              db0: 12, db3: 1
  expired, evicted  4, 0
  cpu               3.8s
```

These figures are not from a run of the example. They are the lines the code prints for the `INFO` reply recorded from a Redis 8 server that the project's statistics test reads.

| Line | From `INFO` |
| --- | --- |
| `server` | `redis_version`, `role` |
| `uptime` | `uptime_in_seconds` |
| `memory` | `used_memory`, `used_memory_peak`, `maxmemory` (`no limit` when 0) |
| `clients` | `connected_clients`, `blocked_clients` |
| `commands` | `instantaneous_ops_per_sec`, `total_commands_processed` |
| `key hit ratio` | `keyspace_hits` over hits plus `keyspace_misses`; `-` before any lookup |
| `keys` | the `dbN:keys=…` lines, for databases that hold any |
| `expired, evicted` | `expired_keys`, `evicted_keys` |
| `cpu` | `used_cpu_sys` plus `used_cpu_user` |

`--json` prints the same readings as JSON. The counts are the whole server's: keys are per numbered database, not per model, and `udb:meta` and `udb:history` are among them. The host's own CPU, memory and disk are not visible to a connection. `stats` does not check the datasource's `version`.

## Studio

`udb studio examples/store/schema.udb` opens the [Studio](/docs/studio) on all three datasources. For `tasks` it lists the hashes under each model's prefix, found by `SCAN`, so the rows have no order; shows each row's fields and time to live; and has a console that runs one Redis command at a time, refusing the ones that would change or block the connection it shares (`SELECT`, `SUBSCRIBE`, `MONITOR` and the like). Its record editor writes the hash with plain `HSET`, `HDEL` and `DEL`, not through the library: fine for these four models, which have no unique value or index to keep, and not something to do on a model that has.

## What the example does not show

The four models use the key, `@@map` and `@@ttl` only. The example has no redis model with `@unique`, `@@index`, `@default`, a relation, a key of several fields or `@@paging`, and no `fn` that runs in Redis. Those are covered in [Keys and models](/docs/redis/keys-and-models) and [Functions](/docs/redis/functions), with a schema of their own.
