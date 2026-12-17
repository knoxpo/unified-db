# Models

A `model` is one collection of records: a table in PostgreSQL, a set of hashes in Redis. This page lists what a model may declare: its fields and their types, every field and model attribute, relations, graph edges, and what a model in a Redis datasource may hold.

```udb
// Prices are whole cents.
model Product in store {
  id          Int         @id
  categoryId  Int         @map("category_id")
  sku         Text        @unique
  name        Text
  description Text
  price       Int
  stock       Int
  /// What the store paid: staff may read it, customers may not.
  cost        Int?        @deny(read, customer)
  specs       Specs
  embedding   Vector(3)?
  updatedAt   Timestamp?  @map("updated_at")
  category    Category    @relation(fields: [categoryId], references: [id], onDelete: Restrict)
  items       OrderItem[]
  reviews     Review[]
  wishedBy    Customer[]  @edge(Wishes.customer)
  addOns      Product[]   @edge(Pairs.addOn)
  addOnFor    Product[]   @edge(Pairs.base)
  suppliers   Supplier[]  @edge(Supplies.supplier)

  @@map("products")
  @@check("price >= 0 AND stock >= 0")
  @@index([categoryId], name: "products_category")
  @@jsonIndex(specs, "$.weightG", type: Int, name: "products_weight")
  @@search(name: "product_text", fields: [name: 2.0, description], analyzer: "english_v1")
  @@vectorIndex(embedding, metric: cosine, name: "products_embedding")
  @@allow(read, customer)
  @@allow(all, staff)
}
```

## Declaring a model

```text
model Name { … }
model Name in source { … }
```

`in source` names the datasource that holds the model ([Several datasources](/docs/language/datasources#several-datasources)). The body holds fields, one per line, and model attributes, which start with `@@`.

A field is a name, a type, and any number of field attributes, each starting with `@`:

```text
name Type @attribute @attribute(arguments)
```

Rules every model follows:

- It needs a primary key of non-null scalar fields: one `@id` field, or `@@id([a, b])`. Not both.
- Field names are distinct, and so are column names.
- An unknown attribute or argument, or an argument left over, is an error at its position.
- A model attribute appears once, except `@@unique`, `@@index`, `@@jsonIndex`, `@@vectorIndex`, `@@search`, `@@check` and `@@allow`, which repeat.

## Field types

| Written | Meaning |
| --- | --- |
| a scalar: `Int`, `Text`, `Decimal(10, 2)`, … | one column of that type ([scalar types](/docs/language#scalar-types)) |
| an `enum` name | a column that holds one of the enum's values |
| a `type` name | one JSON column bound to the shape of that type |
| `T[]` | a list of `T`; lists may nest, up to 8 deep |
| `T?` | the column may be null |
| a model name: `Model`, `Model?`, `Model[]` | a relation, an edge end or a traversal; it holds no column |

`?` comes last: `Text[]?` is an optional list. An unknown type name is an error.

### Enums

```udb
enum OrderStatus {
  pending
  paid
  cancelled
}
```

An enum has one or more distinct values, each a name. In a `@default` an enum value is written bare or as a string: `@default(pending)` and `@default("pending")` mean the same. In a routine it is a string: `status == "pending"`.

### JSON types

A `type` block declares the shape of a JSON value. A model field of that type, or of a list of it, is one JSON column, and the database checks every write against the shape (on PostgreSQL, a `CHECK` on the column). Plain `Json` stays unchecked.

```udb
// Shapes of JSON columns. PostgreSQL refuses a row whose JSON does not match.
type Address {
  street  Text
  city    Text
  country Text
  zip     Text?
}

// A product's fixed specs, and any number of other attributes, each a Text.
type Specs {
  weightG     Int   @min(1)
  color       Text?
  [attribute] Text
}
```

- A type holds fields only. Each is `Bool`, `Int`, `Float`, `Text`, `Json`, an enum, another type, or a list of those. Any other type (`Uuid`, `Timestamp`, `Decimal`, …) is refused: JSON has no such value to check.
- A member marked `?` may be absent or `null`. Every other member is required.
- A member takes four attributes and no others:

  | Attribute | On | Meaning |
  | --- | --- | --- |
  | `@min(n)`, `@max(n)` | `Int` or `Float` | inclusive bounds; whole numbers for `Int`; `min <= max` |
  | `@minItems(n)`, `@maxItems(n)` | a list | bounds on its length; `min <= max` |

- One `[label] Type` line allows keys beyond the declared fields, each holding a `Type` value. Without the line no other key is allowed. A type may consist of that line alone, which makes it a map. A type with neither a field nor the line is refused.
- Types nest up to 8 deep and may not refer to themselves.
- A type is in no datasource: `type Name in source` is refused. A model takes no `[label] Type` line.
- A column of a declared type is PostgreSQL only.

## Field attributes

| Attribute | Meaning |
| --- | --- |
| `@id` | the field is the primary key. One per model |
| `@unique` | no two rows hold the same value |
| `@default(value)` | the value a create that leaves the field out gets |
| `@map("column")` | the column's name when it differs from the field's |
| `@was("old_column")` | the column's earlier name: a push renames it instead of dropping and adding |
| `@relation(…)` | on a model-typed field: a relation ([Relations](#relations)) |
| `@edge(…)` | on a model-typed field: an edge end or a traversal ([Graph edges](#graph-edges)) |
| `@deny(ops, roles)` | those roles may not read or update the column ([Access rules](/docs/language/access#field-deny)) |

`@id`, `@unique`, `@default`, `@map`, `@was` and `@deny` go on scalar fields. A relation field takes only `@relation`, and `@edge` is the only attribute of its field.

### @default

| Value | Fits a field of type |
| --- | --- |
| `uuid()` | `Uuid` |
| `now()` | `Timestamp`, `Timestamp(p)` |
| a string, `"text"` | `Text`; `Varchar(n)` when it has at most `n` characters; an enum when it is one of its values |
| a bare name, `pending` | an enum with that value. Bare `true` and `false` are `Bool` |
| a whole number, `0`, `-1` | `Int` |
| a number with a fraction, `1.5` | `Float`. A `Float` default is written with a fraction: `1.0`, not `1` |
| `name()` | the field's type, where `name` is a function of the schema with no parameters that returns it. `Text` and `Varchar` fit each other |

A default that does not fit its field is refused: `@default does not fit the field type`. No other type takes a default: not `Decimal`, `Date`, `Time`, `Json`, `Bytes`, a list or a declared type.

On PostgreSQL a default is the column's `DEFAULT`, so a row gets it whoever inserts it. A function default (`@default(nanoid())`) is run by the database for each new row and is PostgreSQL only. On Redis the function library fills `uuid()`, `now()` and literal defaults.

```udb
  // A time-ordered public reference, made by the database with the crypto plugin.
  ref        Text        @default(objectId())
```

## Model attributes

| Attribute | Meaning | PostgreSQL | Redis |
| --- | --- | --- | --- |
| `@@id([a, b])` | composite primary key | yes | yes |
| `@@unique([a, b])` | no two rows hold the same values | yes | yes |
| `@@index([a, b], name: "…", unique: true)` | an ordered index. `name` and `unique` are optional | yes | yes |
| `@@jsonIndex(field, "$.path", type: Int, name: "…")` | an index on one path of a JSON field | yes | no |
| `@@vectorIndex(field, metric: cosine, name: "…")` | a nearest-neighbour index over a `Vector` field | yes | no |
| `@@search(name: "…", fields: [a: 2.0, b], …)` | a full-text index over `Text` fields | yes | no |
| `@@check("sql")` | a condition every row satisfies | yes | no |
| `@@map("collection")` | the table name, or on Redis the key prefix. Default: the model's name | yes | yes |
| `@@was("old_collection")` | the collection's earlier name: a push renames it | yes | yes |
| `@@namespace("ns")` | the PostgreSQL schema the table lives in. Default `public` | yes | no |
| `@@storage(MemoryOnly)` | an `UNLOGGED` table. `@@storage(Durable)` is the default | yes | no |
| `@@partition(…)` | the table is stored in pieces by one field | yes | no |
| `@@tenant` | one copy of the table per tenant | yes | no |
| `@@shard(key: f)`, `@@shard(reference)` | a distributed or reference table on a Citus cluster | yes | no |
| `@@allow(ops, roles, where: …, check: …)` | lets roles at rows ([Access rules](/docs/language/access)) | yes | no |
| `@@ttl(seconds)` | a row is removed that long after it was last written | no | yes |
| `@@paging(cursor)`, `@@paging(offset, max: n)`, `@@paging(cursor, offset)` | how a client pages the model's queries ([Paging](/docs/language/paging#paging-a-redis-model)) | no | yes |

There is no `@@edge`: an edge's ends are fields.

### Keys and indexes

- `@@id([a, b])` lists the key's fields. A model has `@id` or `@@id`, never both.
- `@@unique([a, b])` and `@unique` list distinct scalar fields.
- `@@index([a, b])` takes `name: "…"` and `unique: true` or `unique: false`. Without `name`, the index is named `TABLE_COLUMNS_idx` from the mapped table and column names: `things_a_bee_idx`.
- Index names of every kind (`@@index`, `@@jsonIndex`, `@@vectorIndex`, `@@search`) are distinct within a model.
- `@@jsonIndex(field, path, type:, name:)` needs all four. `field` is a `Json` field or one of a declared type; `type` is `Int`, `Text` or `Bool`.
- `@@vectorIndex(field, metric:, name:)` needs a `Vector` field and a `name`. `metric` is `cosine`, `l2` or `ip`, and defaults to `cosine`.

### @@check

One SQL expression over the model's own columns, named the way SQL names them: the column name from `@map`, not the field name.

```udb
  @@map("supplies")
  @@check("lead_days > 0")
```

The parser refuses a second expression, an unknown column, a qualified name (`table.column`) and a subquery. PostgreSQL checks functions and types when the schema is pushed.

### @@search

```udb
  @@search(name: "product_text", fields: [name: 2.0, description], analyzer: "english_v1")
```

`name` and `fields` are required. `fields` lists `Text` fields, each bare (weight 1.0) or with a positive weight.

| Argument | Meaning | PostgreSQL |
| --- | --- | --- |
| `analyzer: "name_vN"` | the text analyzer. Default `"unicode_v1"` | taken: `x_vN` is the text search configuration `x`; `unicode_v1` is `simple` |
| `facets: [status, price: 100]` | facets a request can ask for; a number makes a histogram with that interval, on an `Int` or `Timestamp` field | taken |
| `k1: n`, `b: n` | ranking parameters. Defaults 1.2 and 0.75; `k1 > 0`, `0 <= b <= 1` | refused when changed |
| `stopWords: ["a", "the"]` | words left out of the index | refused |
| `sort: [createdAt: Desc]` | the order of hits when a request names none; one field | refused |
| `rank: [likes: Desc, name]` | tie-break fields | refused |
| `ranking: [Typo, Attribute, Proximity, Exactness, Score]` | ranking rules in order | refused |
| `typo: true` | typo tolerance | refused |
| `prefix: None`, `Last` or `All` | which query words also match as prefixes | refused |
| `distinct: field` | keep the best hit per value of the field | refused |
| `limit: 20` | default page size | refused |
| `highlight: [title]`, `snippets: [body: 30]` | default highlighted fields; excerpt length in words | refused |
| `attributeOrder: [title, body]` | index fields from most to least important | refused |

The language parses and checks all of these. PostgreSQL is the only engine that takes `@@search`, and it takes `analyzer` and `facets` only; the rest are refused when the model is lowered for PostgreSQL, not approximated. Field weights become PostgreSQL's four weight classes, so an index has at most four distinct weights.

### @@partition

Stores the table in pieces by one field. Clients still see one model.

| Form | Field | Pieces |
| --- | --- | --- |
| `@@partition(range: at, every: month, ahead: 3, keep: 24)` | `Timestamp` or `Date` | one per `day`, `month` or `year`. A push makes the current period and `ahead` more (default 3, at most 120). `keep` (1 to 10000) is how many periods `udb partitions` keeps |
| `@@partition(list: region, values: [eu: ["de", "fr"], us: ["us"]])` | `Text`, `Varchar` or an enum | one per named group of values. Group names are distinct and not `default`; a value belongs to one group; enum values must exist |
| `@@partition(hash: id, count: 16)` | any type but `Json`, a declared type, a list or `Vector` | `count` pieces, 2 to 256 |

```udb
// Written by the auditStock trigger. No foreign key: the history outlives a product.
// Stored one month per partition, three months made ahead; `udb partitions` drops months
// older than two years. A query on `at` reads only the months it names.
model StockEvent in store {
  id        Uuid      @default(uuid())
  productId Int       @map("product_id")
  delta     Int
  at        Timestamp @default(now())

  @@id([id, at])
  @@map("stock_events")
  @@partition(range: at, every: month, ahead: 3, keep: 24)
}
```

The field is required (not optional), and the primary key and every unique set include it, because PostgreSQL keeps keys unique within a piece. A `MemoryOnly` model cannot be partitioned.

### @@tenant

Marks a model whose table is copied once per tenant, into the PostgreSQL schema `t_TENANT`. Models without it are shared.

- A tenant model takes no `@@namespace`, and its table name must differ from every shared table in `public`.
- A shared model's `@@namespace` cannot start with `t_`.
- A shared model cannot hold a relation key into a tenant model, and a shared edge cannot end at one. A tenant model may point at shared models and at other tenant models.
- A routine cannot use a tenant model yet: `udb push` refuses it.

### @@shard

Spreads a table over the nodes of a Citus cluster.

```udb
model Country {
  code Text @id

  @@shard(reference)
}

model Customer {
  id     Int     @id
  orders Order[]

  @@shard(key: id)
}

model Order {
  customerId Int
  id         Int
  customer   Customer @relation(fields: [customerId], references: [id])

  @@id([customerId, id])
  @@shard(key: customerId)
}
```

- `@@shard(key: f)` makes a distributed table split by `f`, a required `Int`, `Text`, `Varchar`, `Uuid` or enum field. The primary key and every unique set include it.
- `@@shard(reference)` copies a small table whole to every node.
- A relation or edge between two distributed tables joins shard key to shard key. Any sharded table may point at a reference table; a reference table may point only at another reference table. A sharded table and one that is not cannot be joined by a key in either direction.
- Refused: `@@shard` with `@@tenant` or `@@storage(MemoryOnly)`, and a trigger on a sharded model.

### @@storage

`@@storage(MemoryOnly)` makes an `UNLOGGED` table on PostgreSQL. Two models joined by a relation or an edge must have the same storage.

## Relations

A relation field has a model as its type and holds no column. One side owns the foreign key; the other is a back-reference.

```udb
// A category tree: each category may have a parent.
model Category in store {
  id       Int        @id
  name     Text
  parentId Int?       @map("parent_id")
  parent   Category?  @relation("tree", fields: [parentId], references: [id], onDelete: SetNull)
  children Category[] @relation("tree")
  products Product[]

  @@map("categories")
  @@index([parentId], name: "categories_parent")
}
```

`@relation` takes:

| Argument | Meaning |
| --- | --- |
| `"name"` or `name: "name"` | names the relation. Needed when two relations join the same pair of models |
| `fields: [a, b]` | this model's key fields. The side that lists them owns the foreign key |
| `references: [x, y]` | the other model's fields they point at |
| `onDelete: Restrict`, `Cascade` or `SetNull` | what happens to this row when the row it points at is deleted. Default `Restrict` |

The owning side:

- is `Model` or `Model?`, never a list. It is optional exactly when a key field is nullable.
- lists `fields` and `references` of the same length, with matching types pair by pair.
- references the other model's primary key or one of its unique sets.
- may use `onDelete: SetNull` only when every key field is nullable and none is part of the primary key.

The other side:

- is `Model[]` or `Model?`, without `fields`, `references` or `onDelete`.
- needs exactly one matching owner on the other model: the same relation name, or none on both.

A back-reference without an owner is refused, and so is an owner whose target is unknown. An owner without a back-reference is accepted. Updates of a referenced key are always restricted: there is no `onUpdate`.

## Graph edges

A relation is read by joining. An edge is walked, one step or several, as a graph. An edge model is a model whose rows are edges: two of its fields name its ends, and it may carry columns of its own.

```udb
// One customer follows another.
model Follows in store {
  followerId Int       @map("follower")
  followeeId Int       @map("followee")
  since      Timestamp @default(now())
  follower   Customer  @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee   Customer  @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)

  @@id([followerId, followeeId])
  @@map("follows")
}
```

An edge end is `name Model @edge(from | to, fields: […], references: […], onDelete: …)`:

- An edge model has exactly one `from` end and one `to` end.
- The field's type is the model at that end, not a list and not optional.
- `references` is the end model's primary key, and `fields` are non-null fields of matching types.
- `onDelete` is `Restrict` (the default) or `Cascade`, and is the same on both ends.
- The edge model and the models at its ends have the same storage.

A model at an end may declare traversal fields:

```udb
  following Customer[]   @edge(Follows.followee)
  followers Customer[]   @edge(Follows.follower)
  wishlist  Product[]    @edge(Wishes.product)
```

`following Customer[] @edge(Follows.followee)` lists the customers reached by walking `Follows` edges towards their `followee` end. It is declared on the model at the other end, and its type is a list of the model reached. Walking towards `follower` instead gives `followers`. A traversal declared on the wrong model, or with the wrong type, is refused with the right one named.

Edge ends and traversals are not columns. Each traversal becomes a client call that walks the edge ([Clients](/docs/clients)). On PostgreSQL an edge between one model and itself is walked up to eight steps; an edge between two models is walked one step ([PostgreSQL](/docs/postgresql)).

Edges are PostgreSQL only.

## What each provider takes

One table in the code (`crates/udb-schema/src/caps.rs`) says what a datasource of each provider supports. A model that asks for more is refused by name.

| Feature | PostgreSQL | Redis |
| --- | --- | --- |
| relations | yes | yes, with the limits below |
| `@edge` ends and traversals | yes | no |
| `@unique`, `@@unique` | yes | yes |
| `@@index` | yes | yes |
| `@@jsonIndex`, `@@vectorIndex` | yes | no |
| `@@search` | yes | no |
| `@@partition`, `@@tenant`, `@@shard` | yes | no |
| `@@allow`, `policy`, `@deny` | yes | no |
| `@@check` | yes | no |
| `@default` | yes | yes, except a function default |
| `@was`, `@@was` | yes | yes |
| `@@namespace`, `@@storage(MemoryOnly)` | yes | no |
| `Vector` and `File` columns | `Vector` yes; `File` refused | no |
| columns of a declared `type` | yes | no |
| a primary key of several fields | yes | yes |
| `@@ttl`, `@@paging` | no | yes |
| functions and procedures | yes | yes |
| triggers | yes | no |

## Redis models

A model in a Redis datasource is one hash per row at `PREFIX:KEY`. Its unique values, indexes, defaults and relations are kept by a function library that `udb push` loads into the server ([Redis](/docs/redis)).

```udb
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
```

What a Redis model may hold:

| Taken | Rule |
| --- | --- |
| columns of `Bool`, `Int`, `Float`, `Decimal`, `Text`, `Varchar`, `Bytes`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval`, `Json`, an enum, and lists of these | nullable with `?` |
| `@id`, `@@id([a, b])` | the key, of one field or several |
| `@unique`, `@@unique([a, b])`, `@@index([a], unique: true)` | unique values |
| `@@index([a, b])` | answers equality on its leading fields and a range on the next |
| `@default` with `uuid()`, `now()` or a literal | filled by the function library |
| a relation to a model of the same datasource | see below |
| `@map`, `@was`, `@@map`, `@@was` | `@@map` is the key prefix |
| `@@ttl(seconds)` | whole seconds, 1 or more |
| `@@paging(…)` | the model needs an `@@index` ([Paging](/docs/language/paging#paging-a-redis-model)) |

Further rules, each refused where the schema is read:

- A key field, and a field of `@unique`, `@@unique` or `@@index`, is `Bool`, `Int`, `Text`, `Varchar`, `Uuid`, `Timestamp`, `Date`, `Time` or an enum: the types whose values order as bytes.
- A relation references the other model's primary key.
- A relation cannot point at a model with `@@ttl`: its rows vanish without their `onDelete` running.
- A relation needs an `@@index` that starts with its `fields`, or a unique set equal to them, by which the rows of one parent are found.

```udb
model Team in cache {
  id      Int      @id
  name    Text
  members Member[]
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

A query on a Redis model is answered from its key, a unique value or an index, never by walking every row. Routines over Redis models are in [Functions](/docs/language/functions#redis).

## Renames

`@was("old")` on a field and `@@was("old")` on a model give the earlier name, so a push plans a rename instead of a drop and an add. The earlier name must differ from the current one. `@@was` names a collection in the same namespace.

## Limits

- Column types are checked by the database, not by the generated clients.
- `File` is parsed and no engine stores it.
- A relation between models in different datasources is refused; use a plain column.
- Mixed-case names: SQL folds unquoted identifiers to lower case, so a model named `Post` is the table `"Post"`. Map it with `@@map("posts")` for unquoted use. Generated clients always quote.
