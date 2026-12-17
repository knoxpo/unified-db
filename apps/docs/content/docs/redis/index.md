# Redis

A datasource with `provider "redis"` stores its models as keys in one Redis 7+ server. A row is one hash; unique values, indexes, defaults, relations and routines are kept by a Lua function library that `udb push` loads into the server, and every client call is one `FCALL` of it.

This guide says what happens on the Redis server. The syntax of datasources, models and routines is in the [language reference](/docs/language).

## Declaring the datasource

From `examples/store/sources.udb`:

```udb
// Background tasks and caches: Redis 8. A model here is one hash per row, found by its key.
datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}
```

| Setting | What it does on Redis |
| --- | --- |
| `provider "redis"` | The models `in tasks` become keys, and the datasource gets a function library named `udb_tasks`. |
| `version "8"` | Major versions, comma separated, such as `"7, 8"`. The schema refuses anything below 7 (``version `6`: list Redis major versions, 7 or later, such as "7, 8"``). `udb push` and `udb diff` then refuse a server whose major version is not listed. Without `version`, any server of 7 or later is taken. |
| `url env("NAME")` | The variable that holds a `redis://` or `rediss://` URL. The URL itself is never written to a generated file, a log or the history a push records. |
| `outbox "clock"` or `"counter"` | What version the writes that actions queue for this datasource carry. `"clock"` is the default. See [Semantics](/docs/redis/semantics). |
| `rules` | Refused: ``a redis datasource has no access rules, so it takes no `rules` ``. |
| `cluster { … }` | Refused: ``a redis datasource takes no `cluster`: it declares PostgreSQL's replication``. |

A URL is `redis[s]://[user[:password]@]host[:port][/database]`. The port defaults to 6379. `redis://secret@host` is a password alone, as `redis-cli` reads it. `rediss://` is TLS, verified against the system's root certificates. A query string or fragment is refused, not ignored.

A model says where it lives with `in`:

```udb
// A signed-in session, gone half an hour after it was last written.
model SessionCache in tasks {
  token      Text @id
  customerId Int

  @@map("session")
  @@ttl(1800)
}
```

`udb validate` checks it without connecting:

```text
$ udb validate examples/store/schema.udb
-- datasource store
examples/store/schema.udb: valid for PostgreSQL, 12 tables
-- datasource identity
examples/store/schema.udb: valid for PostgreSQL, 2 tables
examples/store/schema.udb: datasource tasks: valid for Redis, 4 models stored as keys
```

## What a model becomes

| In the schema | On the server |
| --- | --- |
| A row | One hash at `<prefix>:<key>`, such as `session:abc`. Each column is one hash field, holding its tagged value as JSON text: `{"Int":7}`, `{"Text":"gold"}`, `"Null"`. |
| `@@map("name")` | The key prefix. Without it, the model's name. |
| `@id`, `@@id([a, b])` | The part of the key after the prefix. Several fields are joined by `:`. |
| `@unique`, `@@unique([a, b])`, `@@index([a], unique: true)` | One hash `<prefix>@unique:<fields>`, from the values to the row's key. |
| `@@index([a, b])` | One sorted set `<prefix>@index:<fields>`, every score 0, each member the values in an encoding that orders as they do, followed by the row's key. |
| `@default(literal)`, `@default(now())`, `@default(uuid())` | Filled in by the library when a write leaves the field out. |
| A relation to a model of the same datasource | The parent row must exist when the child is written; `onDelete` (`Restrict`, `Cascade`, `SetNull`) runs when the parent is deleted. |
| `@@ttl(seconds)` | `EXPIRE` on the row's hash, started anew by every write of the row. |
| `@@paging(cursor)`, `@@paging(offset, max: n)` | Which ways the library lets a query on this model be paged. |
| `@was("old")`, `@@was("old")` | A push renames the hash field in every row, or moves the rows to the new prefix. |
| A `fn` over the datasource's models | One function of the library, `udb_<datasource>_fn_<name>`. |

The layout, the encodings and the queries are in [Keys and models](/docs/redis/keys-and-models). The two keys udb keeps for itself, `udb:meta` and `udb:history`, are in [Push](/docs/redis/push).

## What is allowed and what is refused

A model may use only what its datasource can hold exactly. Anything else is an error at the schema position when the file is read, by `udb validate`, the language server and every command:

```text
check.udb:7:7: model `S`: @@check is not supported on datasource `cache` (redis)
```

| Feature | Redis | PostgreSQL |
| --- | --- | --- |
| Relations inside the datasource | yes | yes |
| `@unique`, `@@unique` | yes | yes |
| `@@index` | yes | yes |
| `@default` | literal, `now()`, `uuid()` | yes |
| `@was`, `@@was` | yes | yes |
| A primary key of several fields | yes | yes |
| Functions and procedures | yes | yes |
| `@@ttl` | yes | no |
| `@@paging` | yes | no (its client pages already) |
| `chunk` loops | yes | no |
| `outbox` on the datasource | yes | no |
| Triggers | no | yes |
| Actions run in it | no (an action can only queue a `set` or `delete` for it) | yes |
| `@edge` and traversals | no | yes |
| `@@jsonIndex`, `@@vectorIndex`, `@@search` | no | yes |
| `@@partition`, `@@tenant`, `@@shard`, `@@namespace`, `@@storage(MemoryOnly)` | no | yes |
| `@@check` | no | yes |
| `@@allow`, `policy`, `@deny`, `rules` | no | yes |
| `Vector`, `File`, columns of a declared `type` | no | yes |
| A `cluster` block | no | yes |
| `batch` | no | yes |

Inside what Redis allows, the model check refuses these by name:

- A key field, or a field of `@unique` or `@@index`, that is not `Bool`, `Int`, `Text`, `Varchar`, `Uuid`, `Timestamp`, `Date`, `Time` or an enum. These are the types whose stored values order as bytes.

  ```text
  floatkey.udb:7:7: model `S`: `id` is in the key; on datasource `cache` (redis) that takes Bool, Int, Text, Varchar, Uuid, Timestamp, Date, Time or an enum
  ```

- `@default(name())` with a function of the schema, and a default on a list.
- `@@paging` on a model with no `@@index`: `@@paging pages the rows of an index`.
- A relation that references anything but the other model's primary key.
- A relation to a model with `@@ttl`: ``relation `p` is to `P`, which has @@ttl: its rows vanish without their onDelete running``.
- A relation with no `@@index` (or unique set) that starts with its fields: ``relation `p` needs `@@index([pid])` on datasource `cache` (redis): the rows of one `P` are found by it``.
- A relation, edge or rule that reaches a model of another datasource.

What a routine may do is narrower than in PostgreSQL too; see [Functions](/docs/redis/functions).

The key prefix `udb` is udb's own. `udb validate` does not catch a model mapped to it; `udb push` and `udb diff` refuse it: ``the key prefix `udb` holds what udb records; give the model another @@map``.

## Provider and version

The provider picks the engine once, when the schema is read. Each engine answers the same questions through one interface: what it supports, which versions it takes, and what a model or routine may not ask of it. Nothing is approximated: a construct the engine cannot honor exactly is refused.

| | PostgreSQL | Redis |
| --- | --- | --- |
| Oldest major version the schema may name | 17 | 7 |
| What a push is | One transaction per datasource | Steps that are each safe to run again, the record written last |
| Where logic runs | PL/pgSQL functions | One Lua function library |
| What the client sends | SQL | `FCALL` only |

On Redis the version does not change what is generated. The library is the same text for 7 and 8; `version` only decides which servers a push accepts. At push the server is checked:

- its major version is one the datasource lists, and 7 or later;
- it is not a Redis Cluster (`cluster_enabled:1` in `INFO`): a datasource is one server;
- it has `FUNCTION`;
- the rows it holds are in the row format this udb writes (format `1`).

`udb stats` and the Studio do not check the version.

## Limits

- One server. A Redis Cluster is refused at push.
- Functions belong to the server, not to one of its numbered databases. Two schemas that each have a datasource named `cache`, pushed to two databases of one server, share one library `udb_cache`, and the second push replaces the first. Give each its own datasource name.
- A value is stored as tagged JSON text, so another program that reads the hashes sees `{"Text":"gold"}`, not `gold`.
- Whether keys survive a restart is the server's persistence setting. The schema does not set or check it.
- No counters, lists, sets, streams or publish/subscribe as model types.
- The generated clients do not check that the library on the server is the one their schema was pushed with.
- Redis 7, Valkey, TLS and the Cluster refusal have not been run against a live server by the project's recorded test runs, which used `redis:8`.

## In this guide

- [Keys and models](/docs/redis/keys-and-models): key layout, field encoding, unique values, indexes, expiry and the queries a client can run.
- [Push](/docs/redis/push): what `udb push` and `udb diff` do, and what is recorded.
- [Functions](/docs/redis/functions): how `fn` routines become Redis Functions, `chunk` loops, limits and errors.
- [Semantics](/docs/redis/semantics): what is atomic, what is not, and how actions write Redis through the PostgreSQL outbox.
- [Store example](/docs/redis/store-example): the Redis parts of the store example end to end.
