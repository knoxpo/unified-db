# Schema reference

Every block, attribute, type and function a `.udb` file's declarations use, one entry each. Routines (`fn`, `@trigger`, queries, built-ins) are in the [functions reference](/docs/reference/functions). Each entry links to the guide page that covers it in depth.

Under the examples, the **TypeScript** and **Go** tabs show what `udb generate` writes for them, from the reference schema `apps/docs/content/examples/reference.udb`.

## Blocks

| Block | Form | Entry |
| --- | --- | --- |
| `datasource` | `datasource name { provider "…" … }` | [datasource](#datasource) |
| `generator` | `generator name { output "…" … }` | [generator](#generator) |
| `model` | `model Name in source { … }` | [model](#model) |
| `enum` | `enum Name { value … }` | [enum](#enum) |
| `type` | `type Name { field Type … }` | [type](#type) |
| `role` | `role name inherits a, b` | [role](#role) |
| `auth` | `auth { … }`, `auth from Model { … }` | [auth](#auth) |
| `policy` | `policy name on Model { … }` | [policy](#policy) |
| `import` | `import { A, b } from "./file.udb"` | [import](#import) |
| `fn` | a routine | [functions reference](/docs/reference/functions#fn) |

Blocks may come in any order. A name is declared once per file, whatever it names.

### `datasource`

One database the schema is for.

```text
datasource name {
  provider "postgresql" | "redis"
  version  "17, 19"
  url      env("NAME")
  rules    "database" | "client" | "both"
  outbox   "clock" | "counter"
  cluster  { … }
}
```

| Key | Value | PostgreSQL | Redis |
| --- | --- | --- | --- |
| `provider` | `"postgresql"` or `"redis"` | required | required |
| `version` | major versions, comma separated | 17 or later | 7 or later |
| `url` | [`env("NAME")`](#env) | optional | optional |
| `rules` | where [access rules](/docs/language/access) are enforced | default `"database"` | refused |
| `outbox` | the version a queued Redis write carries | refused | default `"clock"` |
| `cluster` | replication, standbys, publications | optional ([Cluster](/docs/language/cluster)) | refused |

```udb
datasource shop {
  provider "postgresql"
  version  "17"
  url      env("SHOP_DATABASE_URL")
}

datasource cache {
  provider "redis"
  version  "8"
  url      env("CACHE_REDIS_URL")
}
```

`udb push` and `udb diff` refuse a server whose major version is not listed. Details: [Datasources](/docs/language/datasources).

### `generator`

A client or diagram that `udb generate` writes.

| Key | Value | Default |
| --- | --- | --- |
| `provider` | `typescript`, `go`, `mermaid`, `drawio` | the block's name |
| `kind` | `client` or `diagram` | from the provider |
| `output` | a directory, relative to the schema file | required |
| `datasources` | datasources whose models the client holds, comma separated | all of them |
| `package` | Go only: the package name | `db` |
| `adapters` | TypeScript only: `node-postgres`, `bun`, `postgres-js`, `node-redis` | `node-postgres, bun, postgres-js` |

```udb
generator typescript {
  output "./typescript"
}

generator go {
  output      "./go"
  datasources "shop"
}
```

A Go client reads one PostgreSQL datasource. Details: [Generators](/docs/language/datasources#generators).

### `model`

A collection: a table on PostgreSQL, one hash per row on Redis.

```text
model Name in datasource {
  field Type @attribute…
  @@attribute…
}
```

`in datasource` is needed when the schema has more than one datasource. A field is `name Type`, `Type?` for optional, `Type[]` for a list. A model has exactly one primary key: [`@id`](#id) or [`@@id`](#id-1).

```udb
model Product in shop {
  id        Int        @id
  name      Text
  stock     Int
  price     Int
  updatedAt Timestamp?
}
```

::tabs output

::tab TypeScript

```ts
export interface Product {
  id: bigint;
  name: string;
  stock: bigint;
  price: bigint;
  updatedAt: bigint | null;
}
```

::tab Go

```go
type Product struct {
	Id        int64      `json:"id"`
	Name      string     `json:"name"`
	Stock     int64      `json:"stock"`
	Price     int64      `json:"price"`
	UpdatedAt *time.Time `json:"updatedAt"`
}
```

::end-tabs

A Redis model:

```udb
model Session in cache {
  token      Text @id
  customerId Int
  tier       Text

  @@index([customerId])
  @@index([tier])
}
```

::tabs output

::tab TypeScript

```ts
export interface Session {
  token: string;
  customerId: bigint;
  tier: string;
}
```

::end-tabs

Details: [Models](/docs/language/models), [Redis keys and models](/docs/redis/keys-and-models).

### `enum`

A fixed set of named values. A field of an enum type takes only those values; a text literal in a routine fits it when it is one of them.

```udb
enum Status {
  pending
  paid
}
```

::tabs output

::tab TypeScript

```ts
export type Status = "pending" | "paid";
```

::tab Go

```go
type Status string
```

::end-tabs

Details: [Enums](/docs/language/models#enums).

### `type`

The shape of a JSON value. A field of this type is a `Json` column whose values the database checks against the shape.

```text
type Name {
  field Type
}
```

Details: [JSON types](/docs/language/models#json-types).

### `role`

A database role clients can run as. `inherits` gives it the rules of other roles.

```text
role name
role name inherits a, b
```

PostgreSQL only. Details: [Roles](/docs/language/access#roles).

### `auth`

The values a rule can read as `auth.name`: passed by the client, or read from a row.

```text
auth { userId Int }
auth from Model { userId = id  role = role }
```

Details: [Auth](/docs/language/access#auth).

### `policy`

An access rule written apart from its model, with a name.

```text
policy name on Model {
  roles  a, b
  allow  read, create, update, delete | all
  where  condition
  check  condition
}
```

Same meaning as [`@@allow`](#allow). Details: [Policy blocks](/docs/language/access#policy-blocks).

### `import`

Brings named declarations from another file or a built-in plugin.

```text
import { A, b } from "./file.udb"
import { nanoid, objectId } from "udb:crypto"
```

Each file must be valid alone. A declaration brings what it needs with it (a model its datasource and enums, a role the roles it inherits). `generator` blocks of an imported file are ignored. Details: [Imports](/docs/language#imports).

---

## Field attributes

| Attribute | Meaning | PostgreSQL | Redis |
| --- | --- | --- | --- |
| [`@id`](#id) | single-field primary key | yes | yes |
| [`@unique`](#unique) | unique value | yes | yes |
| [`@default`](#default) | value on create | yes | yes |
| [`@map`](#map) | column name | yes | yes |
| [`@was`](#was) | earlier column name | yes | yes |
| [`@relation`](#relation) | foreign key | yes | no |
| [`@edge`](#edge) | graph edge | yes | no |
| [`@deny`](#deny) | column privileges | yes | no |

### `@id`

The field is the primary key. One per model; use [`@@id`](#id-1) for a composite key.

```text
id Int @id
```

### `@unique`

No two rows hold the same value. On Redis the library keeps a unique index and refuses a taken value.

```text
email Text @unique
```

### `@default`

The value a create that leaves the field out gets.

```text
@default(value)
```

| Value | Fits |
| --- | --- |
| [`uuid()`](#uuid) | `Uuid` |
| [`now()`](#now) | `Timestamp` |
| `"text"` | `Text`, `Varchar(n)`, an enum value |
| a bare enum value, `true`, `false` | an enum, `Bool` |
| `0`, `-1`, `1.5` | `Int`, `Float` (a `Float` default is written with a fraction) |
| `name()` | a schema function with no parameters returning the field's type. PostgreSQL only |

Not on `Decimal`, `Date`, `Time`, `Json`, `Bytes`, a list or a declared type. Details: [@default](/docs/language/models#default).

### `@map`

The column's name when it differs from the field's.

```text
productId Int @map("product_id")
```

### `@was`

The column's earlier name: a push renames it instead of dropping and adding it.

```text
title Text @was("name")
```

### `@relation`

A foreign key: `fields` on this model point at `references` on the target, which must be its primary key or a unique set.

```text
customer Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)
```

| Argument | Values |
| --- | --- |
| first string | optional relation name |
| `fields` | fields of this model |
| `references` | the target's key or unique fields |
| `onDelete` | `Restrict` (default), `Cascade`, `SetNull` |

PostgreSQL only. Details: [Relations](/docs/language/models#relations).

### `@edge`

A graph edge, queried by traversal rather than by join. On an edge model, two fields name its ends; on another model, a list field walks one edge.

```text
follower  Customer   @edge(from, fields: [followerId], references: [id])
followee  Customer   @edge(to, fields: [followeeId], references: [id])
following Customer[] @edge(Follows.followee)
```

PostgreSQL only. Details: [Graph edges](/docs/language/models#graph-edges).

### `@deny`

Hides a column from roles (`read`) or keeps them from changing it (`update`), even where a rule lets them at the row.

```text
cost Int @deny(read, customer)
```

PostgreSQL only: column privileges. Details: [Field deny](/docs/language/access#field-deny).

---

## Model attributes

| Attribute | Meaning | PostgreSQL | Redis |
| --- | --- | --- | --- |
| [`@@id`](#id-1) | composite primary key | yes | yes |
| [`@@unique`](#unique-1) | unique over several fields | yes | yes |
| [`@@index`](#index) | ordered index | yes | yes |
| [`@@jsonIndex`](#jsonindex) | index on a JSON path | yes | no |
| [`@@vectorIndex`](#vectorindex) | nearest-neighbour index | yes | no |
| [`@@search`](#search) | full-text index | yes | no |
| [`@@check`](#check) | row condition | yes | no |
| [`@@map`](#map-1) | table name or key prefix | yes | yes |
| [`@@was`](#was-1) | earlier table name | yes | yes |
| [`@@namespace`](#namespace) | PostgreSQL schema | yes | no |
| [`@@storage`](#storage) | `UNLOGGED` table | yes | no |
| [`@@partition`](#partition) | table in pieces | yes | no |
| [`@@tenant`](#tenant) | one table per tenant | yes | no |
| [`@@shard`](#shard) | Citus distribution | yes | no |
| [`@@allow`](#allow) | row access rule | yes | no |
| [`@@ttl`](#ttl) | row expiry | no | yes |
| [`@@paging`](#paging) | how clients page | no | yes |

### `@@id`

A composite primary key.

```text
@@id([orderId, productId])
```

### `@@unique`

No two rows hold the same values of these fields.

```text
@@unique([customerId, sku])
```

### `@@index`

An ordered index. Without `name`, it is `TABLE_COLUMNS_idx`. On Redis, an index is what lets a routine or client query a field other than the key.

```text
@@index([customerId, placedAt], name: "orders_by_customer", unique: false)
```

### `@@jsonIndex`

An index on one path inside a `Json` field. All four arguments are required; `type` is `Int`, `Text` or `Bool`.

```text
@@jsonIndex(specs, "$.weight", type: Int, name: "by_weight")
```

### `@@vectorIndex`

A nearest-neighbour index over a `Vector(n)` field. `metric` is `cosine` (default), `l2` or `ip`. Needs pgvector.

```text
@@vectorIndex(embedding, metric: cosine, name: "by_embedding")
```

Details: [Vectors](/docs/postgresql/search-vectors-and-edges#vectors).

### `@@search`

A full-text index over `Text` fields. A field may carry a weight. Query-time settings (`facets`, `sort`, `rank`, `typo`, `prefix`, `highlight`, `snippets`, …) shape what a client's search returns.

```text
@@search(name: "catalog", fields: [name: 2.0, description], typo: true, limit: 20)
```

Details: [@@search](/docs/language/models#search), [Full-text search](/docs/postgresql/search-vectors-and-edges#full-text-search).

### `@@check`

One SQL expression over the model's own column names that every row satisfies.

```text
@@check("lead_days > 0")
```

Details: [@@check](/docs/language/models#check).

### `@@map`

The table's name, or on Redis the key prefix, when it differs from the model's.

```text
@@map("stock_events")
```

### `@@was`

The table's earlier name in the same namespace: a push renames it.

```text
@@was("stock_log")
```

### `@@namespace`

The PostgreSQL schema the table lives in. Default `public`.

```text
@@namespace("billing")
```

### `@@storage`

`MemoryOnly` makes an `UNLOGGED` table, kept out of the write-ahead log. `Durable` is the default.

```text
@@storage(MemoryOnly)
```

### `@@partition`

Stores the table in pieces by one field. The primary key and every unique constraint must include it.

```text
@@partition(range: at, every: month, ahead: 3, keep: 24)
@@partition(list: region, values: [eu: ["de", "fr"]])
@@partition(hash: id, count: 16)
```

`udb partitions` makes pieces ahead and drops those older than `keep`. Details: [@@partition](/docs/language/models#partition).

### `@@tenant`

One copy of the table per tenant, in schema `t_<tenant>`. `udb push --tenant acme` makes or updates one tenant.

```text
@@tenant
```

Details: [@@tenant](/docs/language/models#tenant).

### `@@shard`

Spreads the table over a Citus cluster: `key:` makes a distributed table split by that field; `reference` copies a small table to every node.

```text
@@shard(key: customerId)
@@shard(reference)
```

Details: [@@shard](/docs/language/models#shard).

### `@@allow`

Lets roles read, create, update or delete rows. Rules add up; a role with no rule on a model cannot touch it.

```text
@@allow(read, customer, where: customerId == auth.userId)
@@allow(create, customer, check: customerId == auth.userId)
@@allow(all, admin)
```

PostgreSQL row-level security. Details: [@@allow](/docs/language/access#allow).

### `@@ttl`

A Redis row is removed this many seconds after it was last written. A client can change one row's time with `expire`.

```text
@@ttl(1800)
```

Details: [Expiry](/docs/redis/keys-and-models#expiry).

### `@@paging`

How a client pages a Redis model's queries: `cursor` (`findPage`), `offset` (`skip`, up to `max`, default 1000), or both.

```text
@@paging(cursor)
@@paging(offset, max: 500)
```

Details: [Paging](/docs/language/paging#paging-a-redis-model).

---

## Types

| Type | Meaning | TypeScript (read; written as) | Go |
| --- | --- | --- | --- |
| `Bool` | true or false | `boolean` | `bool` |
| `Int` | 64-bit integer | `bigint`; `rt.IntInput` | `int64` |
| `Float` | finite 64-bit float | `number` | `float64` |
| `Decimal(p, s)` | exact decimal, `1 <= p <= 38` | `rt.Decimal` | `Decimal` |
| `Text` | text | `string` | `string` |
| `Varchar(n)` | text of at most `n` characters | `string` | `string` |
| `Bytes` | bytes | `Uint8Array` | `[]byte` |
| `Uuid` | 128-bit identifier | `string` | `string` |
| `Timestamp`, `Timestamp(p)` | an instant in microseconds; `p` fractional digits, 0 to 5 | `bigint` (microseconds); `rt.TimestampInput` | `time.Time` |
| `Date` | a calendar date | `number` | `time.Time` |
| `Time`, `Time(p)` | a time of day in microseconds | `bigint`; `rt.IntInput` | `TimeOfDay` |
| `Interval` | months plus microseconds | `rt.Interval` | `Interval` |
| `Json` | JSON without a declared shape | `rt.Json` | `json.RawMessage` |
| `Vector(n)` | `n` floats, `1 <= n <= 16000`. PostgreSQL only | `number[]` | `Vector` |
| an enum | its values | a union of string literals | a named `string` type |
| a `type` | JSON of that shape | its interface | its struct |
| `File` | parsed, refused by both backends | | none |

Taken from the generators (`ts_type` in `crates/udb-schema/src/generate.rs`, `column_type` in `crates/udb/src/go.rs`). `T?` is optional (`T | null` in TypeScript, `*T` in Go); `T[]` is a list. What each type becomes in a database is in [PostgreSQL](/docs/postgresql) and [Redis](/docs/redis).

---

## Schema functions

Calls written in a block of the schema, not in a routine.

### `env`

The environment variable that holds a value, read when a command runs. A connection URL can only be written this way, so it never sits in the file.

```text
url env("NAME")
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `NAME` | a quoted string | the variable's name |

`--url` on a command overrides it. Anything other than `env("NAME")` as a `url` is refused. Used by `datasource` `url`, and by `cluster` `url`, `reader` and `connect`.

### `uuid`

A random UUID, made by the client on create.

```text
id Uuid @default(uuid())
```

Fits a `Uuid` field only.

### `now`

The time of the create, set by the client. In a routine, [`now()`](/docs/reference/functions#now) is the database's clock.

```text
createdAt Timestamp @default(now())
```

Fits a `Timestamp` field only.

### `udb:crypto`

A built-in plugin of identifier functions for PostgreSQL defaults.

```text
import { nanoid, nanoidOf, objectId } from "udb:crypto"
```

| Function | Result |
| --- | --- |
| `nanoid(): Text` | 21 characters from `A-Z a-z 0-9 _ -` |
| `nanoidOf(size: Int): Text` | the same with `size` characters, 1 to 255 |
| `objectId(): Text` | 24 hexadecimal characters: 4 bytes of seconds since 1970, then 8 random bytes |

PostgreSQL only: they call built-ins a Redis routine may not. Details: [Plugins](/docs/language#plugins).
