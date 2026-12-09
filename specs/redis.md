# Redis datasource

A `datasource` with `provider "redis"` holds models as keys in a Redis server. It is a
key-value store here and nothing more: a row is found by its primary key, alone. The schema
language is in [schema-language.md](schema-language.md); a schema may place some models in
PostgreSQL and others in Redis (Several datasources).

```
datasource cache {
  provider "redis"
  version  "7, 8"
  url      env("CACHE_URL")
}

model Session in cache {
  token      Text       @id
  customerId Int
  tier       Tier
  tags       Text[]
  seenAt     Timestamp?

  @@map("session")
  @@ttl(3600)
}
```

## What a redis model takes

| Taken | Meaning |
| --- | --- |
| columns of `Bool`, `Int`, `Float`, `Decimal`, `Text`, `Varchar`, `Bytes`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval`, `Json`, an enum, and lists of these | stored exactly; nullable with `?` |
| one `@id` column | the key |
| `@map`, `@@map("name")` | `@@map` is the key prefix (default: the model's name). It is an ASCII identifier, so it has no `:`, and two models of a datasource cannot share one: a key of one model is never another's |
| `@@ttl(seconds)` | the row is removed that many whole seconds after it was last written |

Everything else is refused when the schema is read, by name, such as
`model `Session`: @@index is not supported on datasource `cache` (redis)`:

- relations, `@edge` and traversals; `@unique`, `@@unique`, `@@index`, `@@jsonIndex`,
  `@@vectorIndex`, `@@search`;
- `@@partition`, `@@tenant`, `@@shard`, `@@namespace`, `@@storage(MemoryOnly)`, `@@check`;
- `@@allow`, `policy` blocks, `@deny`, and `rules` on the datasource: Redis has no row
  security, and a client-only check would be the only one;
- `@default`: nothing fills a column in; a client writes every column;
- `@was` and `@@was`: there is no migration to carry a rename;
- a primary key of several fields; `Vector` and `File` columns; columns of a declared
  `type`, whose shape a database checks and Redis does not;
- functions, procedures and triggers over a redis model.

## Storage

- One hash per row at `<prefix>:<key>`: `session:abc`, `Counter:42`. A text, integer or
  UUID key is written as itself.
- Each column is one field of the hash, named as the schema names the field. Its value is
  the client runtime's tagged value in JSON text: `{"Int":7}`,
  `{"Text":"gold"}`, `"Null"`. An `Int` beyond 2^53 and a `Timestamp` in microseconds read
  back exactly.
- A write is `MULTI`, `DEL`, `HSET` of every column, `EXPIRE` when the model has `@@ttl`,
  `EXEC`: a reader sees the old row or the new one, never a mix, and a row never outlives its
  time because a write was cut short.
- Whether keys survive a restart is the server's persistence setting, not the schema's.
- Nothing is pushed: `udb validate` checks the models, and `udb diff`, `push` and
  `partitions` skip a redis datasource. Removing a model leaves its keys in the server.
- `udb stats` and `udb studio` connect to a redis datasource through its `url env("NAME")`:
  `stats` reads the server's `INFO`, and the Studio browses the hashes under each model's
  prefix and runs one command at a time (see Statistics and Studio in
  [postgres.md](postgres.md)). No other `udb` command connects to Redis.
- `version` is recorded and not checked against the server.

## TypeScript client

`udb generate` writes a key-value client for a redis datasource, with `runtime/kv.ts` and
`adapters/node-redis.ts` (yours to edit, like the other runtime files).

```ts
import { createClient as redis } from "redis";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db.ts";

const db = await createClient(nodeRedis(await redis({ url }).connect()));
await db.session.set({ token: "abc", customerId: 7, tier: "gold", tags: [] });
const session = await db.session.get("abc"); // the row, or null
await db.session.expire("abc", 600); // or null: keep it for good
await db.session.ttl("abc"); // seconds left; null: stays; undefined: no row
await db.session.delete("abc"); // false when there was none
```

- `set` writes the whole row, replacing any row with its key, and starts `@@ttl` anew. A
  nullable column left out is null.
- Before anything is sent the client refuses a missing or mistyped column, a value that is
  not one of an enum's, and a field the model does not have, as `Invalid`.
- No call reads or writes more than one row; there is no query by anything but the key.
- An adapter is three functions (`command`, `multi`, `close`); `nodeRedis` takes a connected
  node-redis client.

## Not built

- A Go client for a redis datasource. The Go PostgreSQL client makes the redis writes of
  an action ([schema-language.md](schema-language.md), Actions) over a `Redis` the program
  supplies; it has no model API for redis.
- Reading redis from an action, and writing columns of types other than those listed under
  Actions.
- Secondary indexes, scans, counters, lists, sets, streams and publish/subscribe.
- Defaults, relations and references checked across datasources.
- Checking the server's version, or its persistence setting.
