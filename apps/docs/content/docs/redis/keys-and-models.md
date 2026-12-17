# Keys and models

How a model is laid out in Redis: the row's key, how each field is stored, where unique values and indexes live, how expiry works, and which queries the generated clients can run.

Every structure here is written and read by the function library that `udb push` loads. The clients hold no storage logic: each call encodes its arguments, runs one `FCALL`, and decodes the reply.

## Key layout

A model owns every key that starts with its prefix. The prefix is `@@map("name")`, or the model's name without it. It is an ASCII identifier, so it has no `:`, and it is never `udb`.

| Key | Type | Holds |
| --- | --- | --- |
| `<prefix>:<key>` | hash | One row. |
| `<prefix>@unique:<fields>` | hash | One unique set: encoded values to the row's key. |
| `<prefix>@index:<fields>` | sorted set | One index: a member per row, every score 0. |
| `<prefix>@gone:<key>` | string | The version a row deleted by an action left behind, kept seven days. See [Semantics](/docs/redis/semantics). |
| `udb:meta` | hash | The row format and the models as last pushed. See [Push](/docs/redis/push). |
| `udb:history` | list | One entry per push. |

`<fields>` is the field names joined by `,`: `Visit@index:customerId,at`. A helper key has `@` right after the prefix and a row key has `:`, so a helper key is never a row's.

The four models of the store example (`examples/store/tasks.udb`):

| Model | `@@map` | A row's key | `@@ttl` |
| --- | --- | --- | --- |
| `Task` | `task` | `task:task-1` | none |
| `SessionCache` | `session` | `session:t-zed` | 1800 |
| `ProductCache` | `product` | `product:1` | 300 |
| `RateLimit` | `rate` | `rate:zed` | 60 |

### The key of a row

The part after `<prefix>:` is the key field's value as plain text:

| Key type | Written as |
| --- | --- |
| `Text`, `Varchar`, an enum | the text itself |
| `Int`, `Timestamp`, `Date`, `Time` | its digits |
| `Uuid` | 36 lowercase characters, `8-4-4-4-12` |
| `Bool` | `true` or `false` |

A key of several fields (`@@id([teamId, userId])`) is its parts joined by `:`. In such a key each part has `%` written as `%25` and `:` as `%3A`, so `Member:1:a%3Ab` is team 1, user `a:b`. A key of one field is not escaped.

A key is never null and is never changed by an update: `a key is not updated`.

## Field encoding

Each column is one field of the hash, named as the schema names the field. The value is the client runtime's tagged value in JSON text. This is row format `1`; there is no other.

| Schema type | Stored text |
| --- | --- |
| `Bool` | `{"Bool":true}` |
| `Int` | `{"Int":7}` |
| `Float` | `{"Float":1.5}` |
| `Decimal` | `{"Decimal":{"coefficient":1250,"scale":2}}` |
| `Text`, `Varchar`, an enum | `{"Text":"gold"}` |
| `Uuid` | `{"Uuid":[…16 bytes…]}` |
| `Bytes` | `{"Bytes":[…bytes…]}` |
| `Timestamp` | `{"Timestamp":1797000000000000}`, microseconds since the epoch |
| `Date`, `Time`, `Interval` | `{"Date":…}`, `{"Time":…}`, `{"Interval":{"months":…,"micros":…}}` |
| `Json` | `{"Json":…}` |
| A list | `{"Array":[…]}`, each item in its own tagged form |
| null | `"Null"` |

A write stores every column of the model, a null one as `"Null"`. A reply leaves null fields out and the client reads a missing field as null.

Integers are never turned into Lua numbers on the way to a key or an index, so an `Int` beyond 2^53 and a `Timestamp` in microseconds read back exactly.

A row written by an action also has the field `@v`, its version. It is not a column and no client reads it.

Both generated clients store the same text, so a row one writes the other reads.

## What a write checks

Before its first command, a write refuses:

| Refusal | Code |
| --- | --- |
| A field the model does not have | `Invalid` |
| A value of another type than the field's | `Invalid` |
| A value that is not one of an enum's | `Invalid` |
| A required field that is null and has no default | `Invalid` |
| A null key, or an update that changes the key | `Invalid` |
| `create` of a key that exists | `Conflict` |
| A unique value another row holds | `Conflict` |
| A relation whose parent row does not exist | `Constraint` |

A refusal is the error `UDB:<Code> <message>` and nothing is written.

## Defaults

The library fills a default when a write leaves the field out:

- A literal is stored as written.
- `now()` is the server's clock (`TIME`), in microseconds.
- `uuid()` is a version 4 UUID derived from 16 random bytes the client sends with the call. Lua has no secure randomness of its own. A call without them is refused: `a uuid() default needs 16 random bytes from the client`.

## Unique fields

Each unique set (`@unique`, `@@unique([a, b])`, a unique `@@index`) is one hash. Its hash field is the encoded values; its value is the row's key.

- A write of a value another row holds is refused with `Conflict`: `Item: sku is taken`.
- A row with a null among the set's fields has no entry, so nulls never conflict.
- An entry whose row is gone (it expired) or now holds other values is free: the write removes the stale entry and goes on.

## Indexes

Each `@@index` is one sorted set with every score 0, so Redis orders its members by their bytes. A member is the index's field values, each in an order-preserving encoding, then the row's key, then the key's length as five digits.

| Value | Encoded as |
| --- | --- |
| null | `0`, so null sorts first |
| `Text`, `Varchar`, an enum | `1`, the text with bytes 0 and 1 escaped, then a 0 byte |
| `Uuid` | `1`, then 32 hex digits |
| `Bool` | `10` or `11` |
| `Int`, `Timestamp`, `Date`, `Time` | `1`, then a sign digit, the digit count as two digits, and the digits; a negative number has every digit turned over |

No part is the start of another, and parts compare as their values do. The integer encoding is exact for the whole `Int` range; a sorted-set score is a double and would round past 2^53.

One index is one key. Each write of a row costs one `ZREM` and one `ZADD` per index, O(log N) each.

## Expiry

`@@ttl(seconds)` is an `EXPIRE` on the row's hash. Every write of the row starts it anew: `set`, `create`, `update`, and a write an action queued. A client can change one row's time with `expire`, or keep it for good.

Redis removes an expired row by itself and tells nobody, so its unique and index entries stay behind. The library stays exact by checking on read:

- Every row an index entry names is loaded and compared with the entry. An entry whose row is gone, or has other values now, gives nothing and is removed (`ZREM`).
- A unique value held only by such an entry is free.

Results are exact. Dead entries linger, and take memory, until a read or a write touches them.

A relation to a model with `@@ttl` is refused in the schema: the parent would vanish without its `onDelete` running. A child with `@@ttl` that points at a parent without one is fine.

## Relations

A relation is its `fields` columns and nothing more. On write, each parent row must exist (`EXISTS` on its key), or the write is refused with `Constraint`. A null among the relation's fields skips the check.

On delete of a parent, the rows that refer to it are found through their index, before anything is removed:

| `onDelete` | What happens |
| --- | --- |
| `Restrict` | The delete is refused with `Constraint`: `a Member still refers to this row`. |
| `Cascade` | The children are deleted too, and their children by their own rules. |
| `SetNull` | The relation's fields are set to null in each child. |

Nothing is removed when any `Restrict` row stops it.

## How a query finds its rows

A query is answered from the key, a unique value or an index. A model is never walked row by row.

| Conditions | Path | Commands |
| --- | --- | --- |
| Equality on every field of the key | the row | `HGETALL prefix:<key>` |
| Equality on every field of a unique set | the set, then the row | `HGET prefix@unique:fields`, then `HGETALL` |
| Equality on the leading fields of an `@@index`, an optional range on the next | that range of the index | `ZRANGEBYLEX prefix@index:fields`, then `HGETALL` per entry |
| Any condition on an index's first field | the range of that index | the same |
| No condition, on a model with an `@@index` | the whole of its first index | the same |
| Anything else | refused | `UDB:Invalid <Model>: no key, unique value or index answers this query` |

- Among indexes, the one with the longest run of equalities from its first field is taken.
- Every condition is checked again on each row found. A condition the path did not use narrows the rows the path gave.
- Rows come in the index's order, or reversed with `desc`.
- With `take` the index is read a batch at a time, so the query costs the rows it reads. Without `take` the whole range is one reply, and a query that matches very many rows blocks the server while it runs.

### Paging

A query is paged only in the ways the model's `@@paging` picked. The library refuses the other: `Session has no @@paging(offset): it takes no skip`.

| | `@@paging(cursor)` | `@@paging(offset)` |
| --- | --- | --- |
| The query | `findPage`, which gives the rows and the next cursor | `findMany` with `skip` |
| What a page costs | its own rows, however far in it is | every row before it too: they are read and thrown away |
| The bound | none | `skip + take` is at most `max` (1000 when not given); `skip` needs `take` |
| Rows written or removed between two pages | a row that stayed is given once | rows shift: one may be given twice or missed |

The cursor is the index entry the page stopped at, as hex. It belongs to its conditions and direction. One that lies outside the range the query reads is refused (`the cursor is not one of this query`); one of another query that happens to lie inside it is not told apart. The next cursor is null (Go: `""`) when the index has no entry past the page.

The syntax is in [Paging](/docs/language/paging).

## What the clients can run

Each call below is one `FCALL udb_<datasource>_<op> 0 <Model> <shape as JSON> <values…>`.

| Library function | TypeScript | Go | What it does |
| --- | --- | --- | --- |
| `get` | `get(key)` | `Get(ctx, key)` | The row with this key, or null. |
| `set` | `set(row)` | `Set(ctx, row)` | Writes the whole row, replacing any with its key. A field left out takes its default, or null. |
| `create` | `create(row)` | `Create(ctx, row)` | Writes a new row and gives it back with defaults filled in. `Conflict` when the key exists. |
| `update` | `update(key, changes)` | `Update(ctx, key, changes…)` | Changes the fields given; the row, or null when there is none. |
| `find` | `findUnique(where)`, `findMany({ where, take, skip, desc })`, `findPage({ where, take, after, desc })` | `Find(ctx, Query{…})`, `FindPage(ctx, Query{…})` | Rows by key, unique value or index. |
| `count` | `count({ where })` | `Count(ctx, conds…)` | How many rows pass. Every matching row is read. |
| `delete` | `delete(key)` | `Delete(ctx, key)` | Removes the row and what its relations say goes with it; false when there was none. |
| `ttl` | `ttl(key)` | not in the Go client | Seconds left; null when the row stays; undefined when there is no row. |
| `expire` | `expire(key, seconds)`, `null` to keep | `Expire(ctx, key, seconds)`, `0` to keep | Sets or clears one row's time. |

A condition is a value (equality) or one of the operators: `equals`, `not`, `lt`, `lte`, `gt`, `gte` in TypeScript; `Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge`, `IsNull` on a field in Go.

::tabs client

::tab TypeScript

```ts
import { createClient as redis } from "redis";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db_tasks.ts";

const tasks = await createClient(nodeRedis(await redis({ url }).connect()));

await tasks.sessionCache.set({ token: "t-zed", customerId: 900 });
const session = await tasks.sessionCache.get("t-zed"); // { token, customerId: 900n } or null
await tasks.sessionCache.update("t-zed", { customerId: 901 });
await tasks.sessionCache.ttl("t-zed"); // seconds left, at most 1800
await tasks.sessionCache.expire("t-zed", null); // keep it for good
await tasks.sessionCache.delete("t-zed"); // true
```

::tab Go

```go
db := tasks.New(conn) // conn implements tasks.Redis: Do(ctx, args ...string) (any, error)

err := db.SessionCache.Set(ctx, tasks.SessionCacheInput{Token: "t-zed", CustomerId: 900})
session, err := db.SessionCache.Get(ctx, "t-zed") // nil when there is none
f := tasks.SessionCacheFields
session, err = db.SessionCache.Update(ctx, "t-zed", f.CustomerId.Set(901))
kept, err := db.SessionCache.Expire(ctx, "t-zed", 0) // keep it for good
gone, err := db.SessionCache.Delete(ctx, "t-zed")
```

::end-tabs

The models of the store example have no `@unique` and no `@@index`, so their rows are found by key only. `findMany` or `count` with a condition on another field is refused by the server.

What the clients do before sending:

- The TypeScript client holds the schema's model. It refuses a missing required field without a default, a mistyped value, a value that is not one of an enum's, and an unknown field, as `Invalid`, before the round trip. It also refuses `skip` and `findPage` on a model that did not pick them.
- The Go client holds no model. Its types rule out most of these at compile time, and the library refuses the rest, `Skip` and `FindPage` included.

Errors:

| Code | Meaning |
| --- | --- |
| `Invalid` | The call or a value is not one the model takes, or no key or index answers the query. |
| `Conflict` | A key or a unique value is taken. |
| `Constraint` | A relation: a missing parent, or a `Restrict` child. |
| `Busy` | A push is rebuilding this datasource's indexes. |
| `Range` | A routine's integer left the exact range, or divided by zero. |
| `Raised` | A routine's `raise`. |
| `Configuration` | The server has no such function: run `udb push`. |
| `Transport` | TypeScript only: any other error from the connection. |

## Limits

- The Go client of a redis datasource holds `Bool`, `Int`, `Float`, `Text`, `Varchar`, enums, `Uuid`, `Timestamp`, `Bytes`, `Json` and lists of these. A model with a `Decimal`, `Date`, `Time` or `Interval` column is refused by the generator by name.
- The Go client cannot read the time a row has left.
- The TypeScript `where` type lists every comparable field, not only the ones an index answers. A query no index answers is refused at run time by the server.
- There is no `setMany`, `getMany` or `deleteMany`, and no aggregate in the clients other than `count`. A routine can `sum`, `min` and `max`; see [Functions](/docs/redis/functions).
- A changed column type is not converted in rows already written. See [Push](/docs/redis/push).
- A write made by another Redis client, or by the Studio's record editor, goes around the library: it updates no unique value and no index entry.
