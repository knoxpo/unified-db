# Redis datasource

A `datasource` with `provider "redis"` holds models as keys in a Redis server. A row is one
hash; its unique values, indexes, defaults and relations are kept by a function library
that `udb push` loads into the server, so they change together with the row. The schema
language is in [schema-language.md](schema-language.md); a schema may place some models in
PostgreSQL and others in Redis (Several datasources).

```
datasource cache {
  provider "redis"
  version  "7, 8"
  url      env("CACHE_URL")
}

model Session in cache {
  id         Uuid       @id @default(uuid())
  token      Text       @unique
  customerId Int
  tier       Tier       @default("basic")
  createdAt  Timestamp  @default(now())
  tags       Text[]
  seenAt     Timestamp?

  @@map("session")
  @@index([customerId, createdAt])
  @@ttl(3600)
}

model Member in cache {
  teamId Int
  userId Text
  role   Text
  team   Team @relation(fields: [teamId], references: [id], onDelete: Cascade)

  @@id([teamId, userId])
  @@index([teamId])
}
```

## What a redis model takes

| Taken | Meaning |
| --- | --- |
| columns of `Bool`, `Int`, `Float`, `Decimal`, `Text`, `Varchar`, `Bytes`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval`, `Json`, an enum, and lists of these | stored exactly; nullable with `?` |
| `@id`, `@@id([a, b])` | the key, of one field or several |
| `@unique`, `@@unique([a, b])`, `@@index([a], unique: true)` | no two rows hold the same values; a row with a null among them is not counted |
| `@@index([a, b])` | answers equality on its leading fields and a range on the next, in its order |
| `@default(literal)`, `@default(now())`, `@default(uuid())` | filled in the server when a write leaves the field out. `now()` is the server's clock; a `uuid()` is made from 16 random bytes the client sends with the call, since Lua has no secure randomness |
| a relation to a model of the same datasource | the row it points at must exist; `onDelete` is `Restrict`, `Cascade` or `SetNull`, run when that row is deleted |
| `@map`, `@@map("name")` | `@@map` is the key prefix (default: the model's name). It is an ASCII identifier, so it has no `:`, and two models of a datasource cannot share one: a key of one model is never another's |
| `@was("old")`, `@@was("old")` | a push renames the field in every row, or moves the rows to the new prefix (see Push) |
| `@@ttl(seconds)` | the row is removed that many whole seconds after it was last written |
| `@@paging(cursor)`, `@@paging(offset, max: n)`, `@@paging(cursor, offset)` | how a client may page the model's queries (see Paging); the model has an `@@index` |
| `function`, `procedure` over the datasource's models | compiled into the library; one call each (see Routines) |

A key field, and a field of `@unique` or `@@index`, is `Bool`, `Int`, `Text`, `Varchar`,
`Uuid`, `Timestamp`, `Date`, `Time` or an enum: the types whose values order as bytes.

Everything else is refused when the schema is read, by name, such as
`model `Session`: @@check is not supported on datasource `cache` (redis)`:

- `@edge` and traversals; `@@jsonIndex`, `@@vectorIndex`, `@@search`;
- `@@partition`, `@@tenant`, `@@shard`, `@@namespace`, `@@storage(MemoryOnly)`, `@@check`;
- `@@allow`, `policy` blocks, `@deny`, and `rules` on the datasource: Redis has no row
  security, and a client-only check would be the only one;
- `@default(name())`, a function of the schema, and a default on a list;
- a key, unique or index field of another type (`Float`, `Decimal`, `Json`, `Bytes`,
  `Interval`, a list);
- a relation that references anything but the other model's primary key; a relation to a
  model with `@@ttl`, whose rows vanish without their `onDelete` running; a relation without
  an `@@index` (or `@@unique`) that starts with its fields, by which the rows of one parent
  are found: `relation `team` needs `@@index([teamId])``;
- `Vector` and `File` columns; columns of a declared `type`, whose shape a database checks
  and Redis does not;
- triggers: a write by any other Redis client would bypass them.

## Storage

- One hash per row at `<prefix>:<key>`: `session:abc`, `Counter:42`. A text, integer or
  UUID key is written as itself. A key of several fields is its parts joined by `:`, each
  with `%` and `:` escaped: `Member:1:a%3Ab`.
- Each column is one field of the hash, named as the schema names the field. Its value is
  the client runtime's tagged value in JSON text: `{"Int":7}`,
  `{"Text":"gold"}`, `"Null"`. An `Int` beyond 2^53 and a `Timestamp` in microseconds read
  back exactly: the library never turns one into a Lua number on its way to a key or an
  index. This is row format `1`; there is no other.
- A unique set is the hash `<prefix>@unique:<fields>`, from the values to the row's key. An
  index is the sorted set `<prefix>@index:<fields>`, every score 0, each member the values
  in an encoding that orders as they do (null first) followed by the row's key. Field names
  are joined by `,`: `session@index:customerId,createdAt`. A helper key has `@` after the
  prefix, so it is never a row's.
- **Expiry.** Redis removes an expired row and tells nobody; its index and unique entries
  stay. Every read checks the row an entry names: an entry whose row is gone, or has other
  values now, gives nothing and is removed, and a unique value held only by such an entry is
  free. Results are exact; dead entries linger until a read or a write touches them.
- Whether keys survive a restart is the server's persistence setting, not the schema's.
- `udb validate` checks the models; `udb push` and `udb diff` load the library and record
  the models (see Push); `partitions` and `advise` have nothing to do for a redis datasource.
- `udb stats` and `udb studio` connect to a redis datasource through its `url env("NAME")`:
  `stats` reads the server's `INFO`, and the Studio browses the hashes under each model's
  prefix and runs one command at a time (see Statistics and Studio in
  [postgres.md](postgres.md)).
- `udb stats` and the Studio do not check `version` against the server; `udb push` and
  `udb diff` do.

## The function library

`udb push` compiles the datasource's models and routines into one Lua library,
`udb_<datasource>`, and loads it with `FUNCTION LOAD REPLACE`. A client holds no storage
logic: every operation is one `FCALL` (`udb_cache_set`, `udb_cache_find`,
`udb_cache_fn_<routine>`, …), which Redis runs alone, so a row, its unique values and its
index entries change together and no reader sees a part.

- The library checks what it is sent: a field the model lacks, a value of another type, a
  value that is not one of an enum's, a null for a required field, a taken unique value
  (`Conflict`), a missing parent row (`Constraint`). A refusal is an error
  `UDB:<Code> <message>` and nothing is written. Everything that can refuse a write is
  checked before its first command.
- A server without `FUNCTION` (Redis before 7, some compatible servers) is refused by name
  at push. A Redis Cluster is refused: a function may touch keys of one slot only.
- **Functions are the server's, not a database's.** Two schemas with a datasource of one
  name, pushed to two databases of one server, share one library and the second push
  replaces the first's. Give each its own datasource name.

Source: `crates/udb/src/redis_fn.rs` (the layout of each model, the routine compiler) and
`crates/udb/src/redis_fn.lua` (what they run on).

## Queries

A query on a redis model is answered from its key, a unique value or an index, never by
walking every row. In this order:

| Conditions | How |
| --- | --- |
| equality on every field of the key | the row |
| equality on every field of a unique set | the set, then the row |
| equality on the leading fields of an `@@index`, a range (`<`, `<=`, `>`, `>=`) on the next | that range of the index, in its order or reversed |
| any condition on an index's first field | the range of that index |
| no condition at all, on a model with an `@@index` | the whole of its first index |
| anything else | refused: `no key, unique value or index answers this query` |

Every condition is checked again on each row found, so a condition no index orders (a
*residual*) narrows the rows an index gave. Conditions compare `Bool`, `Int`, `Text`,
`Varchar`, `Uuid`, `Timestamp`, `Date`, `Time` and enum fields. Order is the index's;
`take` stops after that many rows. With `take` the index is read a batch at a time, so a
query costs the rows it reads, not the rows its range holds; without it the whole range is
read in one call, and a query that matches very many rows blocks the server while it runs.

### Paging

A model picks how its queries are paged, and a query then uses what the model picked.
Both are built; neither is on unless the schema says so, and the library refuses the one a
model did not pick (`Session has no @@paging(offset): it takes no skip`).

```
model Visit in cache {
  …
  @@index([customerId, at])
  @@paging(cursor, offset, max: 500)
}
```

| | `@@paging(cursor)` | `@@paging(offset)` |
| --- | --- | --- |
| The query | `findPage({ where, take, after })` gives `{ rows, next }`; pass `next` as `after` | `findMany({ where, take, skip })` |
| What a page costs | its own rows, however far in it is | every row before it too: they are read and thrown away |
| The bound | none | `skip + take` is at most `max` (1000 when not given); `skip` needs `take` |
| Rows written or removed between two pages | a row not changed in between is given once: never twice, never missed | rows shift: one may be given twice or missed |
| Jump to page n | no: pages are walked in order | yes |

- The cursor is the index entry the page stopped at: the values of the index's fields in
  that row and the row's key, as hex. It is not a row count, so it stays right when rows
  before it come and go. `next` is `null` (Go: `""`) when the index has no entry past the
  page.
- A cursor belongs to its `where` and `desc`. One that lies outside the range the query
  reads is refused (`the cursor is not one of this query`); one of another query that
  happens to lie inside it is not told apart.
- A condition no index orders is checked on each row, so a page may hold fewer than `take`
  rows only at the end: the library reads on until the page is full.
- A query answered by the key or a unique value gives one row; its `next` is `null`.
- `max` bounds the work of one call, since an offset query reads `skip + take` rows while
  nothing else runs on the server.
- PostgreSQL models take no `@@paging`: their client has `take`, `skip` and `cursor`
  already ([schema-language.md](schema-language.md)).

## Routines

A `function` or `procedure` whose models are all in one redis datasource is compiled to a
function of the library and runs there in one call, alone: `FCALL udb_cache_fn_visits`.

```
function visits(customerId: Int): Int {
  return count(Visit where Visit.customerId == customerId)
}

procedure forget(customerId: Int) {
  delete Visit where Visit.customerId == customerId
}
```

- Statements: `let`, assignment, `if`, `for` over rows (in key order; with `chunk`, below)
  and over a range,
  `return`, `raise`, `insert`, `update … where`, `delete … where`, calls of procedures.
  Expressions: literals, variables, row and model fields, arithmetic, comparisons,
  `&& || !`, declared functions, `count`, `exists`, `sum`, `min`, `max`, and the built-ins
  `now`, `coalesce`, `length`, `abs`, `concat`, `epochSeconds`. The function forms (`fn`,
  `findOne`, `update(Model, rows, …)`) compile to the same thing.
- **A loop taken a chunk a call.** A `for` over rows reads every matching row and runs its
  body on each inside the one call, and nothing else runs on the server meanwhile. `chunk`
  bounds that:

  ```
  procedure expire(customerId: Int) {
    for (s in Session where Session.customerId == customerId chunk 500) {
      delete Session where Session.token == s.token
    }
  }
  ```

  or, in the function forms, `chunk(500, findMany(Session, { customerId: customerId }), (s) => { … })`.
  Each call reads at most 500 rows along the index that answers the loop, from where the
  call before stopped, runs the body on each, and answers where it stopped, or nothing at
  the end. The generated clients call again until then: `await expire(db, { customerId: 7 })`
  and `db.Expire(ctx, 7)` return when the rows are done.
  - **Each call is whole; the calls together are not.** Another client's writes may fall
    between two chunks, and a call that fails leaves the chunks before it made. A row
    written behind where the loop has reached is done; one written before it is not.
  - The rows come in the order of the index, not of the key as in a plain `for`. A row the
    body moves forward in that index (by changing an indexed field to a later value) is met
    again.
  - The rows of a chunk are read before its body runs, so what the body writes does not
    move the place the next call starts from.
  - The loop is the whole body of a procedure: a statement beside it would run with every
    chunk. Refused where the schema is read: a statement beside it, a `chunk` in a function,
    a `return` inside it, a routine that calls the procedure (it would run the first chunk
    only), and `chunk` in PostgreSQL.
  - A loop without `chunk` is still accepted, unbounded; `udb explain` marks it.
- **Queries.** Each `where` is split when the schema is read: `Model.field == value` and
  ranges are what an index can answer, the rest is checked on each row. One that no key or
  index answers is an error naming the field:
  `` `Session.tier` has no index on datasource `cache` (redis); add `@@index([tier])` or query by `token` ``.
- **Values** are `Bool`, `Int`, `Text`, `Varchar`, `Uuid`, `Timestamp` and enums. Integer
  arithmetic is exact or an error: Lua numbers are doubles, so an operand or result outside
  ±2^53 fails the call with `integer out of exact range`. `/` and `%` are PostgreSQL's
  integer division and remainder. A comparison or sum with null is null, as in SQL.
- **Nothing may fail after a write.** Redis does not undo the earlier writes of a call, so a
  `raise`, or a call of a routine that can raise, that is reachable after an `insert`,
  `update` or `delete` is refused where the schema is read: move the checks first. What the
  schema cannot see is said here: a later write of the same call that the library refuses
  (a taken unique value, a missing parent) leaves the earlier ones made.
- Refused by name: triggers, `Float`, `Decimal` and the other types, `avg`, the other
  built-ins (`round`, `lower`, `upper`, `substring`, `padStart`, `toHex`, `hex`, `byteAt`,
  `randomBytes`), whose result would depend on the server.

## Explain

`udb explain FILE ROUTINE` shows a redis routine as the library runs it
([postgres.md](postgres.md), Explain, for the command). Redis has no planner to ask, so each
query is shown with the path the library takes, chosen as the library chooses it, and the
commands that path runs, with the complexity Redis documents for each:

```
$ udb explain cache.udb forget
procedure forget(customerId: Int)    datasource cache (redis)
  call  FCALL udb_cache_fn_forget 0 <16 random bytes> <customerId>
  cost  1 round trip; the function runs alone on the server, so nothing reads a part of it; a failure after a write undoes nothing
  delete Visit where …
      along the index (customerId, at), equality on customerId: ZRANGEBYLEX Visit@index:customerId,at, O(log N + M) for the M entries in that range of N; then HGETALL per entry, O(fields)
      per row: HGET and HDEL ×1 (unique values), O(1); ZREM ×1 (index entries), O(log N); DEL Visit:<key>
  emitted
    | F["forget"] = function(v_customerId)
    | …
```

| Path | Commands |
| --- | --- |
| the key | `HGETALL prefix:<key>`, O(fields) |
| a unique value | `HGET prefix@unique:fields`, O(1); then `HGETALL` |
| an index | `ZRANGEBYLEX prefix@index:fields`, O(log N + M) for the M entries of the range among N; then `HGETALL` per entry |

- A condition the path did not use is a **residual**: it is checked on each row read, and
  is named.
- A write lists what one row costs from the model's shape: a check and a write per unique
  value, an `EXISTS` per parent, a `ZADD` or `ZREM` per index, `EXPIRE` with `@@ttl`, and
  for a delete the models whose rows refer to it, which are found first.
- A `for` over rows reads every matching row inside the one call and is marked
  `unbounded`; an aggregate says that every matching row is read to answer it.
- These are the commands and their documented bounds, not measurements: nothing is counted
  on a server.

## Writes queued by an action

An action runs in PostgreSQL and queues its redis writes there
([schema-language.md](schema-language.md), Actions). Each becomes one call,
`udb_<datasource>_apply`, with the write's version. The library makes it only when that
version is newer than the one the row holds, in the hash field `@v`, or the one a deleted
row left behind in `<prefix>@gone:<key>`, kept for seven days. A write that is not newer
answers `0` and changes nothing, so the same write twice, or writes out of order, leave the
same row. What a version is made of is the datasource's choice: `outbox "clock"` (the
default) or `outbox "counter"`, a counter under a failover epoch
([schema-language.md](schema-language.md), Actions). The library compares whole numbers and
does not know which it was given. A direct `set` or `update` keeps the row's version; a direct `delete` removes the
row and leaves no version.

## Push

Redis has no catalog, so what a push recorded is the introspection. `udb push FILE` covers
each redis datasource after the PostgreSQL ones; `--datasource NAME` picks one. With `--url`
and no `--datasource` the URL names the PostgreSQL database, so a redis datasource beside it
is skipped, and said.

1. The server is checked before anything: its major version is one the datasource lists
   (7 or later when it lists none); it is not a Redis Cluster; it has `FUNCTION`; and the
   rows it holds are in the format this udb writes (`udb:meta` `format`, absent on a server
   never pushed to). Each refusal names what was found.
2. The file is compared with the hash `udb:meta`, which holds the row format (`1`) and each
   model as it was last pushed, by key prefix, and with the library the server holds.
3. The steps, in this order, each safe to run again:
   - **load the function library**, when its text differs from the server's;
   - **rename keys** for `@@was("old")`: every `old:<key>` becomes `new:<key>`, and the old
     prefix's unique sets and indexes are removed;
   - **rename field** for `@was("old")`, in every row of the model;
   - **rebuild the unique values and indexes** of a model whose recorded shape differs from
     the file's and that has, or had, any: they are removed and written again from the rows.
     Two rows that share a value a new `@unique` forbids stop the push with `Conflict`;
   - **remove keys** of a model the file no longer has, only with `--prune`, and since that
     loses data only with `--accept-data-loss` too: `SCAN` and `UNLINK` under `prefix:` and
     `prefix@`. Without `--prune` the model keeps its keys and its place in the record, with
     a note. Nothing else is removed: not another model's keys, not a key outside every
     prefix.
4. The record and one entry of the list `udb:history` (server time, the steps, the schema
   file's text) are written in one `MULTI`.

`udb diff FILE` prints the steps and writes nothing. Pushing the same file again plans
nothing and records nothing. A push is not one transaction here: a rename or a rebuild walks
the keyspace. While one rebuilds, `udb:meta` holds `building` and every function of the
library answers `Busy`, so nothing reads an index that is half there. The record is written
last, and clears `building`; a push that stops early leaves the old record, and the next
push plans the same steps and rebuilds every index.

A changed column (another type, a new column without a default) is recorded and reported;
rows already written keep the values they were written with. No model may use the key
prefix `udb`.

Source: `crates/udb/src/redis_push.rs`.

## TypeScript client

`udb generate` writes a client for a redis datasource, with `runtime/kv.ts` and
`adapters/node-redis.ts` (yours to edit, like the other runtime files).

```ts
import { createClient as redis } from "redis";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient, visits } from "./unified_db.ts";

const db = await createClient(nodeRedis(await redis({ url }).connect()));
const made = await db.session.create({ token: "abc", customerId: 7, tags: [] }); // defaults filled in Redis
await db.session.findUnique({ token: "abc" }); // by the key or a unique value; or null
await db.session.findMany({ where: { customerId: 7, createdAt: { gte: since } }, take: 20, desc: true });
const page = await db.session.findPage({ where: { customerId: 7 }, take: 20 }); // @@paging(cursor): { rows, next }
await db.session.findPage({ where: { customerId: 7 }, take: 20, after: page.next }); // the page behind it
await db.session.findMany({ where: { customerId: 7 }, take: 20, skip: 40 }); // @@paging(offset)
await db.session.count({ where: { customerId: 7 } });
await db.session.update(made.id, { seenAt: new Date() }); // the row, or null
await db.session.set({ ...made, tier: "gold" }); // the whole row, replacing any with its key
await db.session.get(made.id); // the row, or null
await db.member.get({ teamId: 1, userId: "u1" }); // a key of several fields is an object
await db.session.expire(made.id, 600); // or null: keep it for good
await db.session.ttl(made.id); // seconds left; null: stays; undefined: no row
await db.session.delete(made.id); // false when there was none
await visits(db, { customerId: 7 }); // a routine: one call
```

- Every call is one `FCALL`: the model, the shape of the call as JSON, then each value as
  it is stored. `set` and `create` write the whole row and start `@@ttl` anew; a field left
  out takes its default, or null. `create` refuses a key that exists (`Conflict`); `update`
  changes the fields given and never the key.
- A condition is a value (equality) or `{ equals, not, lt, lte, gt, gte }`. The `where` type
  lists the fields that can be compared; whether a key or an index answers a query is
  decided by the server, which refuses one that none does (`Invalid`).
- Before anything is sent the client refuses a missing required column without a default, a
  mistyped value, a value that is not one of an enum's, and a field the model does not
  have, as `Invalid`. The library refuses the same, and what only it can know, with its
  code: `Conflict`, `Constraint`, `Invalid`, `Busy`, `Range`, `Raised`.
- A server the schema was never pushed to has no library: `Configuration`, with `run udb push`.
- An adapter is three functions (`command`, `multi`, `close`); `nodeRedis` takes a connected
  node-redis client.

## Go client

A `generator` block with `provider "go"` (or named `go`) and `datasources "cache"` writes a
Go client for that redis datasource: `unified_db.go`, and `unified_db_runtime.go` (yours to
edit). It makes the same calls as the TypeScript client and stores the same text, so a row
one writes the other reads.

```go
db := cache.New(conn) // conn is a cache.Redis: Do(ctx, args ...string) (any, error)

made, err := db.Session.Create(ctx, cache.SessionInput{Token: "abc", CustomerId: 7}) // defaults filled in Redis
row, err := db.Session.Get(ctx, made.Id)                                             // nil when there is none
f := cache.SessionFields
rows, err := db.Session.Find(ctx, cache.Query{Where: []cache.Cond{f.CustomerId.Eq(7), f.CreatedAt.Ge(since)}, Take: 20, Desc: true})
rows, next, err := db.Session.FindPage(ctx, cache.Query{Where: []cache.Cond{f.CustomerId.Eq(7)}, Take: 20, After: next}) // @@paging(cursor)
rows, err = db.Session.Find(ctx, cache.Query{Where: []cache.Cond{f.CustomerId.Eq(7)}, Take: 20, Skip: 40})              // @@paging(offset)
n, err := db.Session.Count(ctx, f.CustomerId.Eq(7))
row, err = db.Session.Update(ctx, made.Id, f.SeenAt.Set(time.Now()), f.Note.SetNull())
err = db.Session.Set(ctx, cache.SessionInput{…})          // the whole row
member, err := db.Member.Get(ctx, cache.MemberKey{TeamId: 1, UserId: "u1"})
kept, err := db.Session.Expire(ctx, made.Id, 600)         // 0: keep it for good
gone, err := db.Session.Delete(ctx, made.Id)
count, err := db.Visits(ctx, 7)                           // a routine: one call
```

- `Redis` is one method the program implements over its own driver; the runtime's comment
  shows it for go-redis. Each call is one `FCALL`.
- A model is a row struct, an input struct (a nil field takes its default, or null), a key
  (the field's type, or a struct for a key of several fields) and `<Model>Fields`, whose
  members make conditions (`Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge`, `IsNull`) and changes (`Set`,
  `SetNull`) with the field's own Go type.
- A refusal of the library is an `*Error` with its `Code`: `Conflict`, `Constraint`,
  `Invalid`, `Busy`, `Range`, `Raised`, or `Configuration` for a server never pushed to.
- Columns are `Bool`, `Int`, `Float`, `Text`, `Varchar`, an enum, `Uuid`, `Timestamp`,
  `Bytes`, `Json` and lists of these. A model with a `Decimal`, `Date`, `Time` or
  `Interval` column is refused by the generator, by name: not built yet.
- Not in the Go client: reading the time a row has left (`ttl`), and refusing `Skip` or
  `FindPage` before the call is sent: the Go client embeds no model, so the library refuses
  them.

Source: `crates/udb/src/go_redis.rs`, `crates/udb/src/runtime_kv.go`.

## Not built

- Reading redis from an action. An action writing a redis model with a key of several
  fields.
- Refusing a routine's loop over rows that has no `chunk`, and `setMany`/`getMany`/`deleteMany`.
  Aggregates other than `count` in the client.
- A `where` and `skip` typed per model in TypeScript: `skip` and `findPage` are on every
  store, and refused at run time for a model that did not pick them.
- A `where` type that admits only the queries an index answers: the server refuses the
  others at run time.
- Counting, on the server, the commands a call ran and the rows it read.
- Counters, lists, sets, streams and publish/subscribe.
- Relations and references checked across datasources.
- Checking the server's persistence setting.
- Changing a column's type in rows already written.
- A check, in the generated clients, that the library the server holds is the one their
  schema was pushed with. The clients do not read `udb:meta`.

## Evidence

Run on 2026-12-12 against `redis:8` in Docker.

`UDB_REDIS_URL=... cargo test -p udb --test redis`: `udb diff` prints the steps and writes
nothing; a push loads the library, records the models and plans nothing the second time; a
dropped model's keys stay without `--prune`, stay when `--prune` comes without
`--accept-data-loss`, and go with both, leaving the other model's row; a server of an
unlisted major version and a server whose `udb:meta` says another row format are refused
before anything is written; a `@unique` and an `@@index` added to a model with rows are
built from them; `@@was` moves the rows and `@was` renames the field in each; a `@unique`
two rows share stops the push, every call answers `Busy` until a push completes, and the
next push rebuilds the indexes.

`UDB_REDIS_URL=... npm test` in `clients/typescript` (`test/kv.test.ts`): every type reads
back exactly; defaults are filled in the server; a taken unique value is refused and leaves
nothing behind; an index answers equality, ranges, order, `take` and a residual condition; a
query no index answers is refused; an update moves the row's index entries and unique
value; a row that expires leaves no ghost in an index and frees its unique value; a key of
several fields; a relation refuses a missing parent and its `Cascade` removes the children;
a function and a procedure run in the server.
Run on 2026-12-13 against `redis:8` in Docker, in the same tests: pages of a cursor are the
rows once each in order, across more rows than one read of the index brings and with a
condition no index orders; a row written before the cursor between two pages is neither
repeated nor hides one; a cursor of another query is refused; `skip` passes over rows and
`skip + take` past `max` is refused by the client and by the library; a model without
`@@paging` is refused both.

`UDB_REDIS_URL=... go test ./cache/` in `clients/go`: the same behaviour through the Go
client, and the stored text of a row is the TypeScript client's.

`UDB_PG_URL=... UDB_REDIS_URL=... cargo test -p udb --test outbox`, and the action tests of
both clients: an action that raises queues nothing; queued writes wait in PostgreSQL while
Redis cannot be reached and are made by the next drain; a write the library refuses stays
queued with its reason and does not hold back the write behind it; an older write does not
undo a newer one, nor bring back a deleted row; the same write twice changes nothing.

Run on 2026-12-13 against `redis:8` in Docker, in the key-value tests of both clients: a
procedure whose loop has `chunk 3` does sixty-one rows in twenty-one calls, each from where
the one before stopped; a row written between two calls, behind where they have reached, is
done too; another customer's rows are not touched.

Run on 2026-12-13 against `postgres:17` and `redis:8` in Docker.
`cargo test -p udb --test outbox`: with `outbox "counter"` the versions of three writes are
the timeline and then 1, 2, 3; an action that raises takes no number; a second action waits
for the one that holds the counter (`55P03` under a lock timeout) and is numbered after it;
a drain leaves each redis row its newest write's version; the default pushes no counter
table. With `UDB_PG_PROMOTE_URL` naming a streaming standby of the same server: the standby
is cut off, the primary's next two writes reach Redis, the standby is promoted with its
counter behind, and its first write is made in Redis under the new timeline, while a late
write of the old primary changes nothing. The action tests of both clients pass unchanged
with the schema pushed as `outbox "counter"` (`UDB_OUTBOX=counter`): a client's drain reads
`v` and does not know its kind.

Not run: Redis 7, Valkey, a Redis Cluster and a server without `FUNCTION` (their refusals
are read from `INFO` and the `FUNCTION LIST` reply and were not exercised), TLS, a schema
with a postgresql and a redis datasource pushed together with `--url`, `Restrict` and
`SetNull` on a live server, an index range of more than a few rows.
