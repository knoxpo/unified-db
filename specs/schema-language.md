# Schema language, migrations and generated clients

Experimental. The language, the schema model JSON and the generated client API may
change without a compatibility promise.

One schema file describes collections, relations, graph edges and indexes. The `udb`
binary checks it, makes a database match it, and generates typed clients from it. The
crates are `udb-schema` (language, model, TypeScript and diagram generators) and `udb`
(the `udb` commands, the PostgreSQL planner and the Go generator). A schema targets
PostgreSQL 17 or later ([postgres.md](postgres.md)) and Redis 7 or later
([redis.md](redis.md)).

```
schema.udb ──parse──▶ schema model ──plan against the live database──▶ one transaction of SQL
                           │
                           └──generate──▶ typed client ──▶ runtime and adapter ──▶ the database's driver
```

Nothing here adds a second data path. A push is ordinary SQL and a client sends
parameterized SQL, so privileges, row security, constraints and index maintenance are
the database's.

## Language

```prisma
enum Role {
  ADMIN
  MEMBER
}

type Address {
  street Text
  zip    Text?
  tags   Text[]
}

model User {
  id        Uuid      @id @default(uuid())
  email     Text      @unique
  role      Role      @default(MEMBER)
  profile   Json?
  address   Address?
  createdAt Timestamp @default(now()) @map("created_at")
  managerId Uuid?
  manager   User?     @relation("management", fields: [managerId], references: [id], onDelete: SetNull)
  reports   User[]    @relation("management")
  posts     Post[]
  following User[]    @edge(Follows.followee)
  followers User[]    @edge(Follows.follower)

  @@map("users")
  @@index([role, createdAt])
}

model Post {
  id       Int  @id
  authorId Uuid
  title    Text
  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)

  @@namespace("blog")
  @@search(name: "post_text", fields: [title: 2.0], facets: [authorId])
}

model Session {
  token Text @id

  @@storage(MemoryOnly)
}

model Follows {
  followerId Uuid
  followeeId Uuid
  since      Timestamp @default(now())
  follower   User      @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee   User      @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)

  @@id([followerId, followeeId])
}
```

### Edges

A relation is read by joining; an edge is walked, one step or several, as a graph. An edge
model is a table whose rows are edges: two fields name its ends,
`@edge(from, fields: […], references: […])` and `@edge(to, …)`, and it may carry columns of
its own (`since` above). `references` is the end model's primary key, and `onDelete`
(`Restrict` or `Cascade`) is the same on both ends. An edge model has exactly one `from` end
and one `to` end.

A model at an end declares traversal fields: `following User[] @edge(Follows.followee)` lists
the users reached by walking `Follows` edges towards their `followee` end, so it is declared
on the model at the other end (`follower`'s). Walking towards `follower` instead gives
`followers`. Traversal fields are optional; each becomes a client method with a hop count
(`ReachUserFollowing` in Go, `db.user.reach.following(…)` in TypeScript). An edge between
one model and itself may be walked up to eight steps and never returns the start; an edge
between two models is walked one step, since a second step would read one model's keys as
the other's.

The ends and traversals are not columns and do not appear in the schema's records; the edge
model's own fields do.

### Partitions

`@@partition` stores a model's table in pieces by one field, on PostgreSQL. Clients still
see one model; a query that filters on the field reads only the pieces it needs.

- `range: at, every: month, ahead: 3, keep: 24`: one piece per day, month or year of a
  `Timestamp` or `Date` field, in UTC. A push makes the current period and `ahead` more
  (default 3); `udb partitions` makes new ones as time passes and, with
  `--accept-data-loss`, drops pieces more than `keep` periods old. A default piece takes
  rows outside the window.
- `list: region, values: [eu: ["de", "fr"], us: ["us"]]`: one piece per group of values of a
  `Text`, `Varchar` or enum field, and a default piece for other values.
- `hash: id, count: 16`: rows spread evenly over 2 to 256 pieces.

The field is required, and the primary key and every unique constraint include it, because
PostgreSQL keeps keys unique within a piece. A `MemoryOnly` model cannot be partitioned.
Changing how a pushed table is split, or changing or removing a list or hash piece, would
move rows, and a push refuses it.


### Tenants

`@@tenant` marks a model whose table is copied once per tenant, into schema `t_<tenant>` on
PostgreSQL; models without it are shared. A tenant name is 1 to 40 lowercase letters, digits
and underscores, starting with a letter.

- A tenant model may hold keys into shared models and into other tenant models (its own
  tenant's copy). A shared model cannot hold a key into a tenant model, and a shared edge
  cannot end at one.
- A tenant model takes no `@@namespace`, its table name must differ from every shared table
  in `public`, and shared namespaces cannot start with `t_`.
- Routines cannot use tenant models yet: a routine names one table per model.
- Generated clients name tenant tables without a schema, so the connection picks the tenant:
  `connect(url, SCHEMA, { tenant: "acme" })` in TypeScript, `store.InTenant(ctx, pool,
  "acme", func(db *store.DB) error { … })` in Go, which sets the tenant for one transaction.
  Both refuse a tenant without a schema, and a push refuses while `public` holds a table
  with a tenant table's name, so a connection never falls through to shared rows.

### Shards

`@@shard` spreads a model's table over the nodes of a Citus cluster, on PostgreSQL with the
`citus` extension. `@@shard(key: customerId)` makes a distributed table, split by a hash of
that field; `@@shard(reference)` copies a small table whole to every node.

```
model Country  { code Text @id  @@shard(reference) }
model Customer { id Int @id  orders Order[]  @@shard(key: id) }
model Order {
  customerId Int
  id         Int
  customer   Customer @relation(fields: [customerId], references: [id])
  @@id([customerId, id])
  @@shard(key: customerId)
}
```

- The key is a required Int, Text, Varchar, Uuid or enum field, and the primary key and
  every unique constraint include it: each node keeps keys unique only among its own rows.
- A key or edge between two distributed tables joins key to key (`customerId` to
  `Customer.id` above), so related rows live on the same node. Any sharded table may point
  at a reference table; a reference table may point only at another reference table. A table
  that is not sharded and one that is cannot be joined by a key in either direction.
- Refused: `@@shard` with `@@tenant` or `@@storage(MemoryOnly)`, and triggers on a sharded
  model (Citus does not run them). A sharded model may also be partitioned.

### Access

Who may see and change which rows is declared in the file and enforced by PostgreSQL.

```
role customer
role staff
role admin inherits staff

auth {
  userId Int
}

model Order {
  id         Int  @id
  customerId Int
  total      Int
  note       Text @deny(read, customer)
  @@allow(read, customer, where: customerId == auth.userId)
  @@allow(create, customer, check: customerId == auth.userId && total > 0)
  @@allow(all, staff)
}

policy bigOrders on Order {
  roles customer
  allow read
  where total >= 1000
}
```

- `role name inherits a, b`: a role, with the access of the roles it inherits. Names that
  PostgreSQL keeps (`public`, `postgres`, `none`, `current_user`, `session_user`,
  `current_role`, `pg_…`) are refused, as is a cycle of `inherits`.
- `auth { name Type }`: values a client sets for one transaction, read in conditions as
  `auth.name`. Plain scalar types and enums; names must differ ignoring case. An unset value
  is null, so a condition comparing it is not true and the row is left out.
- `auth from User { userId = id  role = role  orgId = orgId }`: instead, the values and the role
  are read from one row of a model. The client passes only the key, `db.as({ userId: 1 }, …)`;
  the value read into the model's one-field primary key is that key. Each value takes its
  column's type. `role = field` names a column of an enum whose values are all declared roles,
  or `Text`; without it the client passes the role. The row is read once, as the program's own
  login, when the transaction starts; no row, or a role the schema does not declare, is refused.
  Importing `auth` brings the model and every role its role column may hold. A schema has one
  of the two forms; `role` is not a value name in either.
  A role a rule lets update that model must be denied the role column (`@deny(update, role)`),
  or it could change its own role; the schema is refused otherwise. A role allowed to create rows
  of the model can still choose the role of a row it creates: grant `create` there only to roles
  trusted to make accounts.
- `@@allow(ops, roles, where: …, check: …)` and the named form `policy name on Model { roles …
  allow … where … check … }` mean the same; the printer keeps the form written. `ops` is
  `read`, `create`, `update`, `delete`, `all`, or a list. `where` limits the existing rows a
  role reads, updates or deletes; `check` limits the rows it creates or leaves after an
  update (without `check`, an updated row must still pass `where`). A `where` on `create`
  alone, or a `check` on `read` or `delete` alone, is refused.
- Conditions are the routine language (see Routines): bare names are the model's fields,
  `Model.field` reaches the protected row from inside a query, `exists(…)`, `count(…)` and
  the file's functions are in reach. A query inside a condition sees only what the role may
  see: rules apply to it as to any read.
- `@deny(read | update, roles)` on a field keeps those roles from reading or changing that
  column even where a rule lets them at the row. Not on a primary key field, and refused when
  a role it names inherits a role that may still read or update the column.
- **Default deny.** A role reaches only what rules grant it; a model without rules grants
  nothing. Rules add up: a row any rule allows is allowed.
- Requests are restricted when a client runs them as a role: `db.as({ role: "customer",
  userId: 1 }, async (tx) => …)` in TypeScript, `db.As(ctx, blog.Auth{Role: blog.RoleReader,
  UserId: id}, func(tx *blog.DB) error { … })` in Go; with `auth from`, only the key:
  `db.as({ userId: 1 }, …)`, `db.As(ctx, store.Auth{UserId: 1}, …)`. Without it, a connection keeps its login's
  access, as migrations and back-office jobs need. Clients read back the rows they write, so a
  role that creates or updates needs `read` on those rows too.
- PostgreSQL only (see `specs/postgres.md`, Access).

Comments start with `//`. A `///` comment documents what it sits on: `///` lines right
above a model, type, enum, field, enum value or routine, or a `///` comment at the end of
its line. Editors show it on hover; it does not change the schema. Names are ASCII letters,
digits and underscore, at most 128 bytes. A source file is at most 1 MiB.

| Type | Meaning |
| --- | --- |
| `Bool`, `Int`, `Float`, `Text`, `Bytes`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval` | scalars; `Int` is 64-bit, `Timestamp` has microseconds (PostgreSQL types in `specs/postgres.md`, Mapping) |
| `Decimal(p, s)` | decimal, `1 <= p <= 38`, `s <= p` |
| `Varchar(n)` | text of at most `n` characters, as SQL's `VARCHAR(n)` |
| `Vector(n)` | `n` numbers for nearest-neighbor queries; PostgreSQL only (see `specs/postgres.md`) |
| `Timestamp(p)`, `Time(p)` | as SQL's `TIMESTAMP(p)` / `TIME(p)`, `0 <= p <= 5`: the database rounds every assigned value to p fractional-second digits |
| `Json` | JSON without a declared shape |
| `File` | a file in object storage; parsed, and refused by both PostgreSQL and Redis |
| an `enum` name | an enum type with those values |
| a `type` name | `Json` bound to the shape of that type |
| `T[]` | array of `T` |
| `T?` | nullable |

| Field attribute | Meaning |
| --- | --- |
| `@id` | single-field primary key |
| `@unique` | unique constraint on the field |
| `@default(uuid() \| now() \| literal)` | value of the column when a create leaves it out (see Limits) |
| `@default(autoincrement())`, `@default(sequence: "name", start: n, step: n)` | the next number of a sequence the column owns (`<table>_<column>_seq` without a name); an `Int` field; PostgreSQL only |
| `@default(sql: "expression")` | one SQL expression the database runs for each new row; it names no column, checked like `@@check`; PostgreSQL only |
| `@updatedAt` | the database sets this `Timestamp` to `now()` on every update of the row, by a managed `BEFORE UPDATE` trigger `<table>_touch`; PostgreSQL only |
| `@map("column")` | column name when it differs from the field name |
| `@was("old_column")` | the column's earlier name; plans a rename instead of add and drop |
| `@db(Int32 \| Int16 \| Float32 \| NoTimeZone)` | a narrower storage for an `Int`, `Float` or `Timestamp` field or list: `integer`, `smallint`, `real`, `timestamp without time zone`. Clients see the schema type; the database refuses a value the storage cannot hold and rounds a `Float32`. A `NoTimeZone` column holds the UTC time, as Prisma's `DateTime` does. PostgreSQL only |
| `@relation(["name",] fields: […], references: […], onDelete: Restrict \| Cascade \| SetNull \| NoAction)` | foreign key on this model; `NoAction` is PostgreSQL's `NO ACTION`, checked at the end of the statement (a redis datasource treats it as `Restrict`) |
| `@edge(from \| to, fields: […], references: […], onDelete: Restrict \| Cascade)` | an end of an edge model (see Edges) |
| `@edge(Edge.end)` on a `Model[]` field | a traversal: the records one edge away, walking towards that end |
| `@deny(read \| update, roles)` | those roles may not read or change this column (see Access) |

| Model attribute | Meaning |
| --- | --- |
| `@@id([a, b])` | composite primary key |
| `@@unique([a, b])` | unique constraint |
| `@@index([a, b], name: "…", unique: true)` | ordered index; the default name is `<collection>_<columns>_idx` |
| `@@index([a], type: Btree \| Hash \| Gin \| Gist \| Brin, ops: [a: "opclass"], where: "SQL")` | an index of another method, with operator classes, or partial (see Index shapes); PostgreSQL only |
| `@@index(expressions: ["lower(email)"], name: "…")` | an index over SQL expressions of the model's own columns; needs `name`; PostgreSQL only |
| `@@jsonIndex(field, "$.path", type: Int \| Text \| Bool, name: "…")` | JSON path index |
| `@@vectorIndex(field, metric: cosine \| l2 \| ip, name: "…", where: "SQL")` | nearest-neighbor index over a `Vector` field, partial with `where`; PostgreSQL only |
| `@@search(name: "…", fields: [a: 2.0, b], k1: …, b: …, analyzer: "…", stopWords: […], …)` | full-text index over `Text` fields; query-time arguments below |
| `@@map("collection")`, `@@namespace("ns")` | collection name and namespace (default `public`) |
| `@@check("age >= 0")` | a condition every row satisfies: one SQL expression over the model's own column names; repeatable |
| `@@generated(column: "name", type: "tsvector", sql: "to_tsvector('simple', title)")` | a stored generated column the database computes from the model's own columns (the SQL checked like `@@check`) and the model does not expose; `type` as PostgreSQL's `format_type` spells it; an `@@index(expressions: ["name"], …)` may index it; PostgreSQL only |
| `@@storage(MemoryOnly)` | an `UNLOGGED` table on PostgreSQL (default durable; see `specs/postgres.md`) |
| `@@partition(range: f, every: day \| month \| year, ahead: n, keep: n)`, `(list: f, values: [g: ["v", …]])`, `(hash: f, count: n)` | the collection is stored in pieces by one field; PostgreSQL only (see Partitions) |
| `@@tenant` | one copy of the collection per tenant; PostgreSQL only (see Tenants) |
| `@@ttl(seconds)` | a row is removed that long after it was last written; a model in a `redis` datasource only (see [redis.md](redis.md)) |
| `@@paging(cursor)`, `@@paging(offset, max: n)`, `@@paging(cursor, offset)` | how a client pages the model's queries: by a cursor, by `skip` with a cap, or either per query; a model in a `redis` datasource only (see [redis.md](redis.md)) |
| `@@shard(key: f)`, `@@shard(reference)` | a distributed or reference table on a Citus cluster; PostgreSQL with Citus only (see Shards) |
| `@@allow(ops, roles, where: …, check: …)` | lets roles at rows; repeatable; PostgreSQL only (see Access) |
| `@@was("old_collection")` | the collection's earlier name in the same namespace |

A relation field holds no column. The side with `fields` owns the foreign key and is
`Model` or `Model?` (optional exactly when a key field is nullable). The other side
is a back-reference, `Model[]` or `Model?`, and needs exactly one matching owner.
Two relations between the same pair of models need distinct names.

### Index shapes

```
@@index([state], name: "one_active_sprint", unique: true, where: "state = 'active'")
@@index([dueDate], where: "due_date IS NOT NULL")
@@index([labelIds], type: Gin)
@@index([customFields], type: Gin, ops: [customFields: "jsonb_path_ops"])
@@index(expressions: ["lower(email)"], name: "users_email_ci")
```

- `where` and each of `expressions` is one SQL expression over the model's own columns, as
  SQL names them, checked like `@@check`: no subquery, no other table, no second
  expression. PostgreSQL checks functions and types at push.
- An index lists `fields` or `expressions`, not both. Only a `Btree` index can be unique.
  `ops` names each field at most once; a class is lowercase letters, digits and underscores.
  A `Gin` index takes list and `Json` fields; another field needs an operator class.
- A partial or expression unique index is not a key: clients find a record by the primary
  key, `@unique`, `@@unique` and plain unique indexes only.
- A redis datasource refuses every shape but the plain one.

### JSON types

A `type` block declares the shape of a JSON value. A model field of that type, or of
a list of it (`Address[]`), is one `Json` column bound to the shape the type
denotes, and the database checks every write and every stored row against it (on
PostgreSQL, a `CHECK` on the column).

- A type holds fields only: `Bool`, `Int`, `Float`, `Text`, `Json`, enums, other types,
  and lists of those. A member may carry bounds the database checks: `@min(n)` and
  `@max(n)` on `Int` and `Float` (inclusive), `@minItems(n)` and `@maxItems(n)` on a
  list. No other attributes. Anything else (`Uuid`, `Timestamp`, `Decimal`, …)
  is refused, because JSON has no such value for the database to check.
- A member marked `?` may be absent or `null`. Every other member is required.
- Members the type does not declare are rejected (`additionalProperties: false`).
- Types may nest up to 8 deep and may not refer to themselves.
- Changing a type replaces the column's check: the push succeeds only if every stored
  value already fits the new shape. Adding an optional member always fits; adding a
  required one does not while rows exist.
- Plain `Json` stays unchecked.
- `@@jsonIndex` works on a field of a declared type.

### Search settings

`stored: "column"` keeps the weighted document in a stored generated `tsvector` column of
that name, not a field of the model, and indexes it; clients search by the column, and SQL
written by hand can match it (`column @@ websearch_to_tsquery(…)`). PostgreSQL only.

Further `@@search` arguments set how search requests use the index. The language parses
all of them. PostgreSQL takes `facets` and refuses the others, as it refuses `k1`, `b` and
`stopWords` (see `specs/postgres.md`).

| Argument | Meaning |
| --- | --- |
| `facets: [status, price: 100]` | facets a request can ask for; a number makes a histogram with that interval (`Int` or `Timestamp` field) |
| `sort: [createdAt: Desc]` | order of hits when a request names none |
| `rank: [likes: Desc, name]` | tie-break columns after the ranking rules |
| `ranking: [Typo, Attribute, Proximity, Exactness, Score]` | ranking rules in order; empty means score only |
| `typo: true` | typo tolerance on |
| `prefix: None \| Last \| All` | which query words also match as prefixes |
| `distinct: field` | keep the best hit per value of the field |
| `limit: 20` | default page size |
| `highlight: [title]`, `snippets: [body: 30]` | default highlighted fields; excerpt length in words |
| `attributeOrder: [title, body]` | index fields from most to least important |

Facet size and order, typo word lengths, typo-exempt words and per-field typo
switches have no syntax.

### Rules enforced, not approximated

- Every model needs a primary key of non-null fields.
- `references` must be the target's primary key or a unique set, with matching types.
- Related models must share a storage policy. Updates of a referenced key are always
  restricted, so there is no `onUpdate`.
- Unknown attributes, arguments and types are errors with a line and column.
- SQL folds unquoted identifiers to lower case. A model named `Post` is the collection
  `"Post"` in SQL; map it with `@@map("posts")` for unquoted use. Generated clients
  always quote.

### Limits

- **Defaults.** On PostgreSQL `@default` is a column `DEFAULT`, so a row gets it whoever
  inserts it. The TypeScript client also fills `uuid()`, `now()` and literal defaults
  itself on create; a function default is left to the database. On Redis the function
  library fills `uuid()`, `now()` and literal defaults ([redis.md](redis.md)).
- **A type change is a cast.** A changed field type is sent as `ALTER COLUMN … TYPE … USING
  column::type` and needs `--accept-data-loss`, widening changes included. PostgreSQL
  converts the stored values, and the push fails if one cannot be cast.
- **Checks are validated as written.** `@@check` is one SQL expression that names only the
  model's own columns, the way SQL names them, so a mixed-case column is quoted inside
  the string. The parser refuses a second expression, an unknown column, a qualified name
  and a subquery; PostgreSQL checks functions and types at push. On a table the file
  declares, a push drops a check the file does not declare, and the stored rows must
  satisfy a new one.
- **Types are checked by the database, not the client.** Generated clients give a
  declared type a struct or interface, but only the database refuses a value of the
  wrong shape. The TypeScript client filters on Bool, Int, Float, Text and enum members,
  also through nested types: `where: { contact: { member: { home: { lat: { gte: 48.5 } } } } }`.
  An `Int` member compares as a 64-bit integer, a `Float` member as double precision.
  List and free `Json` members have no member filter.
- **Storage.** A collection is durable unless it says `@@storage(MemoryOnly)`. A push
  changes the policy of an existing table with `ALTER TABLE … SET LOGGED` or `UNLOGGED`.
- **History is a record, not a script.** A push compares the file with the live
  database and records itself in `public._udb_migrations`, in the same transaction: time,
  the SQL it ran and the schema text. There is no rollback, and changes made by another
  tool are not in the record. `udb migrate` is the other way to work: each change is first
  written to a `migration.sql` beside the schema file, and the files are applied in order
  (see [postgres.md](postgres.md), Migration files). There are no down migrations.
- **Blocking.** A push is one transaction: indexes are built without `CONCURRENTLY`, and
  schema changes hold their locks until it commits. There are no online builds.
- Roles, rules and column denials are in the language (see Access), as are routines and
  triggers (see Routines), for PostgreSQL only. Restrictive policies, forced row security
  and logins per end user are not.

## Routines

Functions, procedures and triggers are written in the schema file in a small typed language
with braces. It is not SQL: names are the file's model and field names, values are checked
against the schema, and every mistake is a parse error with a line and column, so the editor
shows it through the language server. `udb push` compiles routines to PL/pgSQL
([postgres.md](postgres.md)); a function or procedure over the models of a redis datasource
is compiled into that datasource's function library instead, with the limits
[redis.md](redis.md) lists (Routines).

```
function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise "restock amount must be positive"
  }
  update Product set { stock: stock + amount } where id == productId
}

trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}
```

| Part | Forms |
| --- | --- |
| Declarations | `function name(p: Type, …): Type { … }`, `procedure name(p: Type, …) { … }`, `trigger name before \| after insert, update, delete on Model [when (cond)] { … }` |
| Statements | `let x = e`, `let x: Type = e`, `let r = one(Model where c)`, `x = e`, `new.field = e`, `if (c) { } else if (c) { } else { }`, `for (r in Model where c) { }`, `for (r in Model where c chunk n) { }` (redis only: at most `n` rows a call), `for (i in a..b) { }` (Int from `a` up to, not including, `b`), `return e`, `return`, `raise "message"`, `insert Model { f: e, … }`, `update Model set { f: e, … } where c`, `delete Model where c`, `procedure(args)` |
| Expressions | literals, `null`, `true`, `false`, variables, `new.f`, `old.f`, `r.f`, `Model.f`, `+ - * / %`, `== != < <= > >=`, `&& \|\| !`, parentheses, calls to declared functions, `now()`, `coalesce(…)`, `length`, `lower`, `upper`, `abs`, `round`, `concat`, `substring(t, start, length)` (start counted from 0), `padStart(t, width, fill)`, `toHex(int)`, `hex(bytes)`, `byteAt(bytes, i)`, `randomBytes(n)`, `epochSeconds()`, `count(Model where c)`, `exists(Model where c)`, `sum \| min \| max \| avg(expr where c)` |
| Types | `Bool`, `Int`, `Float`, `Decimal(p, s)`, `Text`, `Varchar(n)`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval`, `Json`, `Bytes`, and the schema's enums |

Names inside a query (`where`, the values of `update`, the value of an aggregate): a bare name
is a variable when one is declared, otherwise a field of the queried model; `Model.field` is
always the field. A condition that uses no field of its model is refused, so `where id == id`
cannot silently match every row. A text literal compared with or stored in an enum must be
one of its values.

Refused, with the reason: unknown models, fields, variables and functions; wrong argument
counts and types; a value of the wrong type for a variable, field, parameter or result;
chained comparisons (`a < b < c`); a non-Bool condition; an `insert` missing a required
field that has no default; a function that can end without `return`; `return` with a value
outside a function; `new` in a trigger that runs only on delete, `old` in one that runs only
on insert; changing `new` in an `after` trigger, changing `old`; `when` that uses `old` with
insert or `new` with delete, or that queries a model; an unused variable; a name declared
twice; a keyword as a name.

Not in the language: exceptions and handlers, loops other than over rows and Int ranges, dynamic SQL, raw
SQL (see SQL blocks), overloads, statement-level triggers. Semantics are PostgreSQL's, including null
handling and integer division.

### SQL blocks

What the language cannot say (dynamic SQL, recursive queries, sequences, exception
handlers, statement-level triggers) is written in PostgreSQL's own language inside a `sql`
block, quoted as PostgreSQL quotes a body, `$tag$ … $tag$`:

```
sql $$
CREATE OR REPLACE FUNCTION set_key() RETURNS trigger LANGUAGE plpgsql AS $body$
BEGIN
  EXECUTE format('SELECT %L || %s', 'T-', NEW.id) INTO NEW.key;
  RETURN NEW;
END $body$
$$

sql $$ CREATE TRIGGER tasks_key BEFORE INSERT ON tasks FOR EACH ROW EXECUTE FUNCTION set_key() $$
```

- A block holds exactly one `CREATE OR REPLACE FUNCTION`, `CREATE OR REPLACE PROCEDURE` or
  `CREATE [CONSTRAINT] TRIGGER … ON table` statement; anything else, or a second statement,
  is refused at the block. A function or procedure is made in `public`; a trigger's table is
  a table of the schema. A body is written `AS $x$ … $x$`: a SQL-standard `BEGIN ATOMIC`
  body, with its semicolons, is refused.
- Only the header is read, to name the object. PostgreSQL checks the rest at push, and the
  language server shows nothing inside the text.
- A push manages it like a routine: a changed body is replaced in place, a changed header
  (parameters, result) drops the function first, a removed block drops it. The comment of
  a function is set through the server's one function of that name, so overloads are refused
  by the push. Changing a function that a trigger outside the schema depends on fails.
- PostgreSQL only, and only in a schema with at most one `postgresql` datasource. Blocks in
  imported files are not read yet. `udb explain` does not list them.
- The text is kept exactly as written; `udb format` does not touch it.

Formatting keeps a routine's text exactly as written, comments included.

### Function forms

The same routines are written with one declaration, `fn`, and with data operations that
are functions. This is the current spelling; the keyword forms in the rest of this section
(`function`, `procedure`, `trigger`, `action`, `update … set … where`, `one(… where …)`)
still parse, mean the same, and are shown as deprecated by the language server.
`examples/store/logic.udb` is written this way.

```
fn orderTotal(orderId: Int): Int {
  let total = sum(OrderItem, { orderId: orderId }, (item) => item.qty * item.unitPrice)
  if (total == null) {
    return 0
  }
  return total
}

@trigger(after, [insert, update, delete], on: OrderItem)
fn keepOrderTotal(new: OrderItem?, old: OrderItem?) {
  let orderId = coalesce(new.orderId, old.orderId)
  update(Order, { id: orderId }, { total: orderTotal(orderId) })
}

@action
fn signIn(customerId: Int, token: Text): Customer {
  let customer = findOne(Customer, { id: customerId })
  if (customer == null) {
    raise("no such customer")
  }
  afterCommit(() => set(SessionCache, { token: token, customerId: customer.id }))
  return customer
}
```

- **Declarations.** A `fn` with a return type is a function; without one it is a procedure,
  which `@procedure` may say outright. `@trigger(before|after, [events], on: Model)` makes
  it a trigger, with `when: condition` as an optional last argument; its parameters are
  `new: Model?` and `old: Model?`, either or both, and a row it does not take cannot be
  used. `@action` makes it an action; `@action(in: datasource)` names the PostgreSQL
  datasource it runs in. A routine takes one attribute.
- **Which rows.** A record, `{ field: value }`, is equality on every field named; its values
  are variables and expressions, never the model's own fields. Anything else is a function
  of the row: `(row) => row.qty > 0 && row.orderId == orderId`. An empty record is refused.
- **Reads.** `let row = findOne(Model, rows)`; `findMany(Model)` or `findMany(Model, rows)`
  for `each`, `batch` and an action's `return`; `count(Model, rows)`, `exists(Model, rows)`,
  and `sum`, `min`, `max`, `avg` as `sum(Model, rows, (row) => value)` with `rows` optional.
- **Writes.** `insert(Model, { … })`, `update(Model, rows, { … })`, `delete(Model, rows)`. A
  value computed from the row being updated is a function of it:
  `update(Product, { id: id }, (product) => { stock: product.stock - 1 })`.
- **`raise("message")`**, and `let`, `if`, `return`, `for (i in a..b)` and `new.field = value`
  as before.
- **`each(rows, (row) => { … })`** runs row by row in primary key order, each run seeing
  what the one before wrote. `let rows = findMany(…)` is not held: the rows are read where
  `each`, `batch` or `return` uses the variable, so a write, a call or a loop between the two
  is refused. Write `findMany(…)` at the use instead.
- **`chunk(n, rows, (row) => { … })`** is `each` taken at most `n` rows a call, for a loop
  over the rows of a redis model; the keyword form is
  `for (row in Model where condition chunk n) { … }`. It is the whole body of a procedure,
  and the generated client repeats the call until the rows are done
  ([redis.md](redis.md), Routines). In PostgreSQL it is refused: a loop there runs inside
  one transaction, and `batch` is what makes it set-based.
- **`afterCommit(() => …)`** holds the `set` and `delete` of redis models an action makes,
  one or a block of them. Their values are taken in the transaction and the writes are made
  after it commits. In a `fn`, a redis write outside `afterCommit` is an error; nothing else
  may go inside it. It emits what the bare `set` of the keyword form emits.
- **`batch(datasource, rows, (row) => { … })`** is a loop that must run as set-based
  statements. It names its datasource: leaving it out, or naming one the schema does not
  declare, is an error that lists the datasources. Every model in it, the rows included, must
  belong to that datasource; a model of another one is an error at the model that names
  both, and so is `afterCommit`. A `batch` inside a `batch` and a `batch` over a redis
  datasource are refused. What makes a batch set-based is in "Batch" below.

Not in the function forms yet: list parameters (`Int[]`) and loops over them, a `findMany`
variable that is held across writes, and lambdas anywhere but the argument places above.

### Batch

`udb push` compiles a `batch` to statements over the whole set, whatever the number of
rows: one that finds the first check to fail, then one per write.

```
fn ship(orderId: Int) {
  batch(store, findMany(Item, { orderId: orderId }), (item) => {
    let product = findOne(Product, { id: item.productId })
    if (product.stock < item.qty) {
      raise("not enough stock")
    }
    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })
  })
}
```

```sql
SELECT CASE WHEN (p.stock < i.qty) THEN 1 END INTO _udb_check
  FROM item i LEFT JOIN product p ON p.id = i.product_id
  WHERE i.order_id = $1 AND (p.stock < i.qty) ORDER BY i.order_id, i.product_id LIMIT 1;
IF _udb_check = 1 THEN RAISE EXCEPTION USING MESSAGE = 'not enough stock'; END IF;
UPDATE product t SET stock = t.stock - i.qty
  FROM item i LEFT JOIN product p ON p.id = i.product_id
  WHERE i.order_id = $1 AND t.id = i.product_id;
```

Row by row, a run sees what the runs before it wrote; set-based, a statement sees the rows
as they were before it. The two agree only when no run reads or rewrites what another
wrote. The parser proves that from the schema, or refuses at the `batch` with the reason and
points to `each`; a body that is independent in fact but not by these rules is refused,
never run wrongly. A batch therefore gives exactly what `each` with the same body gives,
except the order in which rows are written, which a batch says does not matter. The rules:

- **Shape.** Reads first, `let x = findOne(Model, key)`; then checks,
  `if (condition) { raise("…") }` with no `else`; then writes, `insert`, `update` and
  `delete`. Anything else in the body is refused by name: a loop, a `let` of a value, an
  assignment, a procedure call, an `if` that does more than `raise`, `return`.
- **Keys.** `findOne`, `update` and `delete` name their row by equality on every field of
  the model's key or of one of its unique indexes, with values taken from the loop's row and
  from what is fixed outside the loop. So each finds at most one row, and `findOne` is a
  join.
- **An update's rows are distinct.** The fields of the row that an `update`'s key uses,
  together with the fields the rows were chosen by with `{ field: value }`, must hold a key
  or unique index of the model looped over. `Item` above has `@@id([orderId, productId])`
  and the loop fixes `orderId`, so two of its rows cannot name one product. Without that the
  error says which `@@unique` would do.
- **One write per model**, never to the model looped over, and never changing a field the
  write finds its row by. An `insert` does not go to a model `findOne` reads. A `let` row is
  not used by a write that comes after its model was written.
- **Nothing reads behind the proof's back.** No declared function is called and no model is
  queried inside the body; the rows looped over are not chosen by a query of a model the
  batch writes, nor by a declared function if it writes anything. A `delete`, or an `update`
  of a referenced field, must not reach through a foreign key the rows of a model the batch
  reads.
- **Triggers.** No trigger the writes fire, nor anything such a trigger calls or sets off,
  may write a model the batch reads or writes. This needs every routine, so it is found when
  the whole schema is read, as an error at the routine that holds the batch. A file parsed
  alone does not see triggers declared in a file that imports it.
- **Checks** are found in the order the row loop would meet them: the first row in key
  order that fails any check, and that row's first failing check, give the message.

`crates/udb/tests/pg.rs` runs the same bodies as `each` and as `batch` on the same data in
two databases and compares every table, with orders that ship, that fail a check, and that
fail two different checks on different rows.

Not done: a batch over a list parameter, a batch over a redis datasource, conditional
writes, and aggregating rows that name the same target (`group by`), which would lift the
distinct-rows rule.

## Actions

An action is an operation a client runs by name, written in the routine language. It is the
one declaration that may name models of two datasources: it runs in one PostgreSQL datasource
and may write rows of redis models.

```
action signIn(customerId: Int, token: Text): Customer {
  let c = one(Customer where id == customerId)
  if (c == null) {
    raise "no such customer"
  }
  set Session { token: token, customerId: c.id, tier: c.tier }
  return c
}

action paidOrders(customerId: Int): Order[] {
  return all(Order where Order.customerId == customerId && status == "paid")
}

action signOut(token: Text) {
  delete Session where token == token
}
```

| Part | Forms |
| --- | --- |
| Declaration | `action name(p: Type, …) { … }`; with a result, `: Type`, `: Model` (one row, or none) or `: Model[]`; then `in datasource` to name the PostgreSQL datasource it runs in |
| Statements | every routine statement, and `set RedisModel { f: e, … }`, `delete RedisModel where key == e`, `return row` for `: Model` (a variable from `let row = one(Model where …)`), `return all(Model where c)` for `: Model[]` (in primary key order) |

How it runs:

- `udb push` compiles an action to one function in its PostgreSQL datasource
  ([postgres.md](postgres.md)). Everything in the body is evaluated there, the values a `set`
  stores included. A `set` or `delete` of a redis model writes nothing to Redis: it inserts
  the write into the **outbox**, the table `_udb_outbox` that the push creates in a
  datasource whose actions write redis. The row commits, or rolls back, with everything else
  the action did.
- A client calls the function in one transaction and commits it. Then it **drains** the
  outbox: it takes the queued writes in order, makes each by one call of the redis
  datasource's function library ([redis.md](redis.md)), and deletes its row. A `set`
  replaces the whole row, with its unique values and index entries, and starts its `@@ttl`
  anew; a column `set` leaves out takes its default, or null.
- **The two are not one transaction, and no write is lost.** If the action raises,
  PostgreSQL commits nothing and nothing is queued. If Redis cannot be reached, or the
  library refuses a write, PostgreSQL is already committed and the write stays in the
  outbox with its error and a count of attempts, and the client's error says PostgreSQL is
  committed. The drain goes on with the writes behind it: one write that cannot be made
  does not hold back another row's, a delete least of all. The next drain, by any client or
  by `udb outbox drain`, tries it again. Delivery is at least once. Between the commit and
  the write a reader sees PostgreSQL's new state and redis's old one.
- **Order, and the version of a row.** Every queued write carries a version, by default the
  database's clock in microseconds when it was queued, then its place in its action (the
  other kind, a counter, is below). The library makes
  a write only when its version is newer than the one the redis row holds, and a `delete`
  leaves its version behind for a week. So the outcome for a row is the same whatever order
  the writes arrive in and however often: an older `set` that arrives late neither undoes a
  newer one nor brings a deleted row back. Two actions that write one redis row at the same
  time are ordered by that clock, not by which committed first. A row written directly by
  the key-value client keeps the version it had. After a failover to a server whose clock is
  behind, writes are refused as older until it catches up.
- **The redis datasource picks the versions**, with `outbox`. Both kinds are built; a
  datasource uses one.

  ```
  datasource cache {
    provider "redis"
    outbox   "counter"   // or "clock", the default
  }
  ```

  | | `outbox "clock"` | `outbox "counter"` |
  | --- | --- | --- |
  | A version is | the PostgreSQL server's clock in microseconds, then the write's place in its action | the server's timeline (the failover epoch), then a counter kept in one row of `_udb_outbox_counter` |
  | Two actions that write one redis row | ordered by the clock, not by which committed first | ordered as they committed: the second waits for the first |
  | Actions that write redis | run side by side | take turns, from an action's first redis write to its commit; an action that raises takes no number |
  | After a failover | to a server whose clock is behind, writes are refused as older until it catches up | every write of the new primary is newer than every write of the old one, whatever its counter had reached |
  | A clock set back on the same server | the same refusal | no effect |
  | Several PostgreSQL datasources writing one redis datasource | allowed: clocks compare, as well as clocks agree | refused where the schema is read: two counters say nothing of each other |

  The epoch is PostgreSQL's timeline, which grows with every promotion of a standby and
  every point-in-time recovery; an action reads it from the name of the write-ahead log file
  being written. A version is `timeline × 10^15 + counter`. It is the epoch of physical
  replication only: a database that takes over through logical replication (a subscriber)
  has a timeline of its own, and is not covered. `outbox` on a PostgreSQL datasource is
  refused. Changing a datasource from one kind to the other is not handled: its redis rows
  keep the versions they have, and a clock's is always the larger number, so after
  `clock` to `counter` the rows actions wrote before refuse every write until they are
  deleted directly and their memory of a delete (a week) has passed.
- A write that is made takes the older writes of the same redis row out of the outbox:
  they could never be made, and one left waiting past the week a delete is remembered
  would bring the row back.
- One drain runs at a time for a database (an advisory lock). Another waits for it, up to
  five seconds, so an action's writes are made by the time its call returns, by its own
  drain or the one before it; past that the caller is told they are still queued.
- A write that depends on another row's (a child whose parent is set by the same action)
  is refused until that one is made, and is made by the next drain.
- What redis could not take is refused in the database, before the commit: a null key, a null
  value for a required column, a value that is not one of an enum's, a Float that is not
  finite.
- A value reaches redis as the text the key-value client stores for it, so a row an action
  writes is read by that client exactly. The bytes are the same too, except that a Float may
  spell its exponent differently (`1e-07` for `1e-7`).

Refused where it is written, with a line and column:

- A model of a second PostgreSQL datasource: `` `Audit` is in datasource `other` and this
  action already uses `main`; an action runs in one postgresql database``. Likewise a second
  redis datasource.
- A redis model anywhere but `set` and `delete`: `` `Session` is in redis datasource `cache`;
  an action can only `set` it or `delete` it by its key``. An action cannot read redis.
- `set` outside an action, `set` on a PostgreSQL model, a `set` that leaves out a required
  column, a `delete` of a redis model by anything but `key == value`.
- A redis model with a column an action cannot hand over. It takes `Bool`, `Int`, `Float`,
  `Text`, `Varchar`, an enum, `Timestamp` and `Uuid`, and a key of `Text`, `Varchar`, `Int`,
  `Uuid` or an enum: `` `Blob.v` is Json; an action cannot write it to redis yet``.
- A result `: Model` whose model has a `File` or `Vector` column.
- An action with a result that can end without `return`; `return` with a value in one
  without; a row of another model; a routine that calls an action (`` `a` is an action; a
  client calls it``); an action named like another routine.
- An action that names no PostgreSQL model in a schema with no PostgreSQL datasource; or in
  one with several, unless it says which: `action signOut(token: Text) in store { … }`. `in`
  takes a declared PostgreSQL datasource, and every PostgreSQL model the action names is in it.

Limits:

- An action that writes redis cannot be called inside a client transaction or `as`: nothing
  has committed there when it returns. The client refuses it. An action that only uses
  PostgreSQL can, and is part of that transaction. Inside client-checked `as` no action runs,
  as no routine does.
- Under database rules an action runs as its caller, so row rules apply to what it reads and
  writes.
- `all` takes no order or limit. A `@@tenant` model is refused at push, as in any routine.
- A redis model an action writes has a key of one field.
- Under `rules "database"` the outbox has no policy of its own: the role that runs an action
  must be able to insert into `_udb_outbox`, and the one that drains to read and delete.

Clients (`examples/store` calls one from both):

- TypeScript: `signIn(db, { customerId: 1, token: "t" }): Promise<Customer | null>`, `Promise<Order[]>`,
  `Promise<T | null>` for a value, `Promise<void>`. The PostgreSQL client takes the redis
  connection as `createClient(adapter, { redis })`; the `unified_db.ts` that opens every
  datasource passes the redis datasource's adapter itself. An action drains after its
  commit; `db.orm.drain()` does it on its own and gives `{ made, failed, stuck? }`, `stuck`
  the first failure. Writes that could not be made are a `UnifiedDbError` with code
  `Transport`.
- Go: `db.SignIn(ctx, redis, 1, "t") (*Customer, error)`, `([]Order, error)`, `(*T, error)`,
  `error`. `redis` is a `Redis`, one method (`Do(ctx, args ...string) (any, error)`) the
  program implements over its own driver; an action that writes none does not take it.
  `db.Drain(ctx, redis)` drains on its own. A write that could not be made is an
  `*ActionError`.
- `udb outbox status FILE` prints how many writes wait and the ones that failed, with their
  errors; `udb outbox drain FILE [--watch]` makes them, and exits 1 when one cannot be made.
  Both read each datasource's URL from the variable the schema names.

## Function defaults

A field may default to a function of the schema that takes no parameters and returns the
field's type: `id Text @id @default(nanoid())`. The database runs it for each new row; the
clients leave the column out. PostgreSQL only, like routines.

## Other keys in a type

A `type` may end with one `[name] Type` line: keys beyond its fields are allowed, and each
must hold a `Type` value, with `?` and bounds as for a field. Without the line no other key
is allowed. A type may consist of the line alone, which makes it a map.

```
type Labels {
  env   Text
  owner Text?
  [key] Text
}
```

PostgreSQL checks it, as part of the column's `CHECK`. Clients: TypeScript
`[key: string]: …` (the union of the line's type and the fields' types, as TypeScript
requires), Go a `Key map[string]string` field whose JSON methods merge it with the fields
and read each field from its exact key.

## Imports and plugins

```
import { Money, Account, cents } from "./billing.udb"
import { nanoid, objectId } from "udb:crypto"
```

An import brings named models, types, enums, roles, routines and the `auth` block from
another file, found relative to the importing file, or from a plugin built into the tools
(`"udb:…"`). Each file is parsed on its own, so it must be valid alone. A declaration brings
what it needs to stay valid, as if written in the importing file in its own file's order:

- a model: the enums and types of its fields, the models its relations, edge ends and
  traversal fields reach (and so, in turn, theirs), the roles its rules and `@deny` name,
  `auth` when its rules read it, and the functions its defaults and rules call;
- a type: the enums and types of its fields; a role: the roles it inherits;
- a routine: the routines it calls, read from the file that declares them.

A role no rule names is not brought: import the roles clients run as by name. A name may be
declared once across the files: the same declaration reached through two imports is taken
once, and one brought along that is also declared in the importing file is refused at the
import. An imported `auth` and one declared in the importing file must be the same.

Imports form no cycles, so models that refer to one another share a file. One parse reads
at most 256 files and 16 MiB, each file at most 1 MiB. Errors inside an imported file are
reported at the import with the file's own line and column. Generator blocks of imported
files are ignored. Schema text without a file location can import only built-in plugins.
`examples/store` is split this way: its `schema.udb` holds the generators and a few imports.

A plugin is an ordinary schema file of routines and types. The one built in today:

| `udb:crypto` | |
| --- | --- |
| `nanoid(): Text` | 21 characters from `A-Z a-z 0-9 _ -`, from cryptographically random bytes |
| `nanoidOf(size: Int): Text` | the same with `size` characters, 1 to 255 |
| `objectId(): Text` | 24 hexadecimal digits: 4 bytes of seconds since 1970, then 8 random bytes |

`objectId` differs from MongoDB's ObjectId: it has 8 random bytes where MongoDB has 5 random
bytes and a 3-byte counter. Random bytes on PostgreSQL come from the pgcrypto extension.

## Generators

```
generator typescript {
  output "./typescript"
}

generator go {
  output  "./go/store"
  package "store"
}
```

`provider` defaults to the block's name: `typescript` or `go` for a client, `mermaid`
or `drawio` for diagrams (below). `output` is a
directory relative to the schema file. Other keys are options; `package` names the Go
package (default `db`). `udb generate FILE` runs every block. Generators and routines are
not part of the schema model that generated clients embed.

`kind` says what a generator makes: `"client"` (provider `typescript` or `go`) or
`"diagram"` (provider `mermaid` or `drawio`). A provider of the other kind is refused.
Without `kind`, the provider says.

`datasources "main, cache"` names the datasources whose models a client holds; all of them
when absent.

- A TypeScript client of one datasource is `unified_db.ts`. Of several, it is
  `unified_db_<datasource>.ts` each and a `unified_db.ts` whose
  `createClient({ main: adapter, cache: adapter })` opens them together and returns
  `{ main, cache, close() }`. A redis datasource's client is a key-value one
  ([redis.md](redis.md)); `runtime/kv.ts` and the `node-redis` adapter are written with it.
- A Go client holds one datasource; with several in the schema, name it. For a `redis` one
  it is the client [redis.md](redis.md) describes (Go client).
- A diagram draws the whole schema and takes no `datasources`.

```
generator web {
  kind     "client"
  provider "typescript"
  output   "./web/db"
}
```

### Diagrams

Two more providers write diagrams of the schema instead of a client:

```
generator mermaid {
  output   "./diagrams"
  diagrams "er, usecase"     // default: er, class, usecase, sequence
}

generator drawio {
  output "./diagrams"
}
```

`mermaid` writes one `.mmd` file per diagram; `drawio` writes `schema.drawio` with a page
per diagram. Both say the same thing. `udb diagram FILE --format mermaid|drawio --out DIR
[--diagrams LIST]` writes them without a block. Only a file whose first line carries
`@generated` is replaced.

| Diagram | File (Mermaid) | Shows |
| --- | --- | --- |
| `er` | `er.mmd` | Each model as a table: fields with `PK`, `FK`, `UK`; one crow's-foot link per relation, from the side holding the foreign key. An edge model links to both its ends |
| `class` | `class.mmd` | The same as UML classes with multiplicities, plus enums and JSON types, and what kind of table a model is (`edge`, `memory`, `tenant`, `partitioned`, `sharded`) |
| `usecase` | `usecase.mmd` | Roles as actors, `inherits` as an arrow to the parent; one use case per operation on a model that a rule allows, linked to each role the rule names, labelled with its `where` and `check`. A field `@deny` is noted on the use case |
| `sequence` | `sequence-MODEL.mmd` | For each model with rules, each allowed operation: role, client, database, the rules that let it in, the triggers the write fires (before, then after) and the models those triggers write |

Limits, stated rather than approximated:

- A model without rules has no use case and no sequence: nothing may reach it.
- Sequences show access to models. Function and procedure bodies are not drawn.
- `er` in Mermaid has no enums, JSON types or table kinds; `class` has them. A Mermaid
  attribute type is one word, so `Decimal(10,2)?` is the word `Decimal` with the full type
  beside it.
- Mermaid has no use case diagram; `usecase.mmd` is a flowchart drawn as one.
- Relation fields, indexes, checks and defaults are not drawn.
- The draw.io pages are laid out on a plain grid; rearrange them in draw.io.
- A sequence file whose model no longer has rules is not removed.

## Datasource

```
datasource db {
  provider "postgresql"
  version  "17, 19"
  url      env("DATABASE_URL")
}
```

A schema without one leaves the choice to the command run: `--url`, else `DATABASE_URL`.

- `provider` is required: `"postgresql"` or `"redis"` (see Several datasources, and
  [redis.md](redis.md)).
- `version` lists the major versions the schema may be applied to: PostgreSQL 17 or later,
  Redis 7 or later. `udb push`, `diff` and `partitions` refuse any other PostgreSQL server
  before reading it:
  `the server is PostgreSQL 18; the schema's datasource `db` is for version 17, 19 only`.
  Without it, any supported server (17 or later) is accepted. A Redis server's version is
  not checked: nothing is pushed to it.
- `url env("NAME")` names the environment variable holding the connection URL. The URL itself
  is never written in the file, so its password stays out of version control. `--url` overrides
  it; without either, `DATABASE_URL` is read.
- `outbox "clock"` or `outbox "counter"`, on a redis datasource: what versions the writes
  actions queue for it carry (see Actions).
- `rules` says where access rules are enforced:
  - `"database"` (the default): row security and privileges that `udb push` makes; `as`
    switches to the role.
  - `"client"`: push makes no roles, privileges or policies (and removes those it made), and
    the generated TypeScript and Go clients apply the rules themselves inside `as`. Any other
    connection to the database (psql, raw SQL, another program) is not restricted at all.
  - `"both"`: the database enforces them and the clients check them first.

  Client checks follow the database's meaning: reads see only the rows the role's rules allow,
  and a column `@deny` hides is absent, so a query naming it fails. Updates and deletes reach
  only rows the role may read and change. A created or updated row must pass the rule before
  the transaction commits, and setting a denied column is refused. Raw SQL, graph walks,
  full-text `search` in TypeScript, JSON patches and routine calls are refused inside `as`,
  since the client cannot see into them. With `"client"`, a rule whose condition queries
  another model (`exists`, `count`, …) is refused at `udb generate`: the client cannot filter
  that inner query as the database would.

The schema model clients embed carries the datasource's provider, versions and `rules` and,
with client checks, the rules compiled to SQL per model and role; never the URL variable.

### Cluster

A `postgresql` datasource may say what its server's replication should be. It is opt-in: a
datasource without `cluster` parses, generates and pushes exactly as before.

```
datasource main {
  provider "postgresql"
  url      env("DATABASE_URL")
  cluster {
    manage "auto"                        // or "verify": compare only, change nothing
    system   { wal_keep_size "1GB" }     // ALTER SYSTEM SET: the whole server
    database { synchronous_commit "remote_apply" }   // ALTER DATABASE … SET
    synchronous "any 1 (eu, us)"         // becomes synchronous_standby_names
    standby eu {
      slot "eu"                          // physical slot on the primary
      lag  "5s"                          // how far behind it may be: ms, s, min, h
      url  env("DATABASE_EU_URL")        // optional: the standby is asked as well
    }
    standby us { slot "us" }
    reader env("DATABASE_READER_URL")    // a read endpoint: clients may read through it
    publication orders_feed { tables Order, OrderLine }
  }
}

datasource reports {
  provider "postgresql"
  url      env("REPORTS_URL")
  cluster {
    subscription orders_feed {
      from    main.orders_feed             // a publication another datasource of this file declares
      connect env("MAIN_REPLICATION_URL")  // how the reports server reaches main
    }
  }
}
```

- A standby's name is its `application_name`, which is how the primary lists it.
- The checker keeps no table of PostgreSQL parameters; the server is asked at push. Refused
  offline, at their place: an empty block or an empty `system`/`database`; a name set twice;
  `synchronous_standby_names` (it comes from `synchronous`); a value that holds a connection
  string (`primary_conninfo`, anything with `://`, `host=`, `password=`); a parameter whose
  value the server runs as a shell command (a name ending in `_command`), loads as code
  (`…_library`, `…_libraries`, `dynamic_library_path`, `jit_provider`) or reads to decide who may connect
  (`hba_file`, `ident_file`); a `synchronous`
  line that names an undeclared standby or counts more than it names; a published model
  that is `MemoryOnly`, has no primary key or is not of this datasource; a standby `url` or
  `reader` beside a `@@shard` model; `cluster` on a `redis` datasource.
- **`subscription`** goes in the datasource that receives the rows. The models its
  publication lists become **mirrors** in that datasource: tables a push creates there with
  the same columns, primary key and indexes, which replication fills. A mirror has none of
  the model's relations, defaults, access rules, search or vector indexes, and no routine
  or trigger of the publishing datasource runs there. The generated client of the
  subscribing datasource reads a mirror and has nothing that writes it. Refused: a
  publication the named datasource does not declare; a subscription from its own
  datasource; one without `from` or `connect env("NAME")`; a published model that is
  `@@partition`, `@@shard` or in a `@@namespace`; a mirror whose table name a model of the
  subscribing datasource already has.
- The schema model clients embed carries a standby as its name, slot, lag and whether it
  has a `url`, and a subscription as its name, datasource and publication; never a variable
  name. A subscribing datasource's model lists its `mirrors`.

What `udb push`, `udb cluster check` and `udb stats` do with it: [postgres.md](postgres.md),
Cluster.

### Several datasources

```
datasource main {
  provider "postgresql"
  url      env("MAIN_DB")
}

datasource cache {
  provider "redis"
  url      env("CACHE_URL")
}

model Customer in main {
  id Int @id
}

model Session in cache {
  token      Text @id
  customerId Int

  @@ttl(3600)
}
```

A schema may declare any number of datasources, each its own database. `model Name in
source` says which one holds a model.

- With one datasource, a model written without `in` is in it. With several, every model
  names one: `model `Order`: the schema has several datasources; write `model Order in NAME``.
- Enums, types, roles and `auth` are in no datasource: all of them share these. A `type`
  written with `in` is refused. Each database, and each client, is given only the ones its
  own models use: roles and `auth` only when a model there has a rule, and a function over
  no model only where a default or routine calls it (everywhere, when nothing does).
- Nothing crosses from one datasource to another, because no statement or transaction spans
  two databases. Refused: a relation, edge or traversal to a model in another datasource; a
  rule condition that reads one; a function, procedure or trigger that uses models of two.
  A plain column holding another model's key is allowed; nothing checks it. The one
  exception is an action (see Actions): it runs in one PostgreSQL datasource and queues
  writes to a redis one, which its client makes after the commit and outside it.
- A model may use only what its datasource supports. One table says what each provider
  takes, so the parser, the language server and every command refuse the same thing in the
  same words: `model `Session`: @@check is not supported on datasource `cache` (redis)`.
  `@@ttl` is refused on PostgreSQL; a redis model takes what [redis.md](redis.md) lists.
- **One engine, two interfaces.** What the language asks of an engine goes through its
  `Dialect` (`crates/udb-schema/src/dialect.rs`): its capabilities, the server versions it
  takes, and what it refuses of a model and of a routine. What a command asks of a live
  server goes through its `Backend` (`crates/udb/src/backend.rs`): whether the datasource
  may be applied to it (`check`), what it reports about itself (`stats`), what a push would
  run (`diff`), the push (`push`), and what a push leaves until every datasource is pushed
  (`settle`: a subscription; nothing on Redis). `udb push` and `udb diff` open each
  datasource's server and call these without asking which engine it is. What a push is
  differs behind them (`crates/udb/src/push.rs`): PostgreSQL's is one transaction over the
  shared tables and each tenant's, with the cluster's steps around it; Redis's is steps
  that are each safe to run again, recorded last. Tenants and `--no-cluster` are options a
  redis datasource does not read. The generators still branch on the provider, and
  `partitions`, `migrate` and `cluster check` are PostgreSQL's own. A third engine is
  a `Provider` variant, an arm of `dialect::of` and of `backend::connect`, and what the
  compiler then lists.
- Two tables of one name are allowed when they are in different datasources.
- Imports: importing a model written `in source` brings that datasource along, and a
  datasource can be named in an import. Two different datasources of one name are refused.
  A model written without `in` does not bring its file's datasource: it is placed in the
  importing schema's only one.
- With several datasources each needs `url env("NAME")`; `DATABASE_URL` names none of them.
- The schema model a client embeds carries one datasource: a client is generated per
  datasource (see Generators).

## Commands

A schema with several datasources: `udb validate`, `diff`, `push`, `partitions` and `advise`
cover each `postgresql` datasource in turn, each with its own connection, transaction and
migration history, printing `-- datasource NAME` before each. `--datasource NAME` picks one;
`--url` needs it. A push that fails at a later datasource leaves the earlier ones applied.
`udb validate` also checks the redis models; `udb push` loads their function library and
records them ([redis.md](redis.md), Push). `udb stats`
and `udb studio` read every datasource, redis ones included.

```sh
udb validate schema.udb                     # offline check
udb format schema.udb                       # standard spacing; comments kept
udb lsp                                     # language server for editors
udb diff schema.udb                         # the SQL push would run
udb push schema.udb [--accept-data-loss] [--prune]
udb generate schema.udb                     # every generator block in the file
udb diagram schema.udb --format mermaid|drawio --out docs [--diagrams er,class,usecase,sequence]
```

The connection URL is `--url`, else the variable the datasource names with `url
env("NAME")`, else `DATABASE_URL`. The other commands (`info`, `migrate`, `partitions`, `tenants`,
`advise`, `stats`, `studio`, `import`, `completions`, `help`) are in [postgres.md](postgres.md); `outbox` is
under Actions.

- **push** plans against the live database and runs the whole plan in one transaction,
  with its entry in the migration history. Any failure rolls all of it back.
- **diff** reads the database and prints the SQL a push would run, with the data loss and
  notes it would report. It changes nothing.
- Dropping a field or collection is refused without `--accept-data-loss`.
- Collections the file does not declare are left alone unless `--prune`.

## Schema model (IR)

The schema model is the serialized `udb_schema::Schema`: enums, JSON types and models,
each model with its fields (scalar or relation), keys, indexes, search indexes and edge
definition. It is the contract between the language and every generator. The TypeScript
client embeds it as `SCHEMA` and needs no other description of the data.

The model starts with `"version"`, today `1`. The client file is regenerated on every
`udb generate` and the runtime files beside it are written once, so the two can come from
different versions of `udb`; a runtime reads one version and refuses any other, naming both
and `udb generate --upgrade-runtime`. `udb` reads a model without a version as the current
one and refuses any other number.

A datasource's engine is one of a closed list, `postgresql` and `redis`. There is no
default: a provider outside the list is a parse error that names the list, and code that
depends on the engine names each one, so nothing falls back to PostgreSQL.

## Generated TypeScript client

A `typescript` generator block makes `udb generate` write `unified_db.ts`, regenerated
each time, and what it runs on, `runtime/` and `adapters/`, written once and then the
project's own: nothing is installed, and the files may be read and changed (see "Clients
the project owns" in
[postgres.md](postgres.md)). Their source is [clients/typescript](../clients/typescript),
where they are tested. The runtime is TypeScript source that Node 22.18 or later and Bun run
directly; it needs `JSON.rawJSON` and `JSON.parse` source access for exact integers and
refuses to load without them.

```ts
import { createClient } from "./unified_db.ts";
import { nodePostgres } from "./adapters/node-postgres.ts";

const db = await createClient(nodePostgres(process.env.DATABASE_URL!));
const ann = await db.user.create({
  data: { email: "ann@example.com", name: "Ann", posts: { create: [{ id: 1, title: "Hello" }] } },
  include: { posts: true },
});
const authors = await db.user.findMany({
  where: { posts: { some: { title: { contains: "hello", mode: "insensitive" } } } },
  orderBy: { email: "asc" },
  include: { posts: { orderBy: { id: "desc" }, take: 10 } },
  take: 20,
});
await db.read(async (tx) => tx.post.findMany()); // one snapshot, read only; on a standby when the client has one
await db.transaction(async (tx) => {
  await tx.post.update({ where: { id: 1 }, data: { title: "Hi" } });
  await tx.user.delete({ where: { email: "old@example.com" } });
});
db.close();
```

Per declared `type`: an interface. Per model: an interface, and a delegate with
`findMany`, `findFirst`, `findUnique`, `create`, `createMany`, `update`, `updateMany`,
`upsert`, `delete`, `deleteMany`, `count`, `aggregate`, `groupBy`, plus `traverse` (edge
models), `reach` (traversal fields), `search` (models with a search index), `nearest`
(vector fields) and `patchJson`. Conditions cover comparisons, `in` and `notIn`, null
tests, text matching, `AND`/`OR`/`NOT`, and relation conditions `some`, `every`, `none`,
`is`, `isNot`. A list of scalars, stored as a PostgreSQL array, also takes `has` (`@>` one
value), `hasSome` (`&&`), `hasEvery` (`@>`) and `isEmpty` (`= '{}'`, or `<>` for `false`),
the operators a GIN index serves; `hasSome: []` matches nothing, `hasEvery: []` every
list, and a null list none of them. A list of lists, or of a declared type, has none.
`groupBy` takes `having`, shaped as its results: `count`, and `sum`, `avg`, `min`, `max` by
field, each a value or comparison operators, with `AND`, `OR` and `NOT`
(`having: { sum: { views: { gt: 10 } }, count: { gte: 2 } }`). `aggregate` takes none. Nested writes are `create`, `connect`, `disconnect` and `delete` inside
`data`. The `Orm` class offers the same operations by model and field name for code that
has no generated types, taking the schema model JSON, with `select` and raw SQL
(`queryRaw`, `executeRaw`).

Behaviour to rely on:

- Values are always sent as parameters. Names come only from the schema model.
- Every write runs in a transaction. Nested writes, `upsert` and `createMany` each use
  one. A read with `include` is one statement and so one snapshot (see "Reads with
  include" in [postgres.md](postgres.md)).
- A transaction is `REPEATABLE READ`. Conflicts are thrown, not retried; retry in a new
  transaction. An unknown commit outcome is the error code `CommitUnknown` and is never
  retried.

Known costs, marked in the code:

- `createMany` sends one `INSERT` per record.
- `updateMany`/`deleteMany` with a relation condition first read the matching
  primary keys.
- A cursor pages by primary key only. `groupBy` orders groups by its `by` fields and takes
  no `orderBy`, `take` or `skip`.
- `upsert` is a lookup followed by a create or an update in one transaction.

| Schema type | Read as | Written as |
| --- | --- | --- |
| `Int`, `Time` | `bigint` | `bigint`, or a `number` that is a safe integer |
| `Timestamp`, `Timestamp(p)` | `bigint` microseconds since the Unix epoch | `bigint`, or a `Date`; with a precision the stored value is the rounded one |
| `Float` | `number` | finite `number` |
| `Date` | `number` of days since 1970-01-01 | the same |
| `Text`, `Varchar`, enums | `string` (enums as a union of their values) | the same |
| `Uuid` | lower-case hyphenated `string` | any-case, hyphens optional |
| `Bytes` | `Uint8Array` | the same |
| `Decimal` | `{ coefficient: bigint, scale: number }` | the same |
| `Interval` | `{ months: number, micros: bigint }` | the same |
| `Json` | JSON value; integers beyond 2^53 as `bigint` | JSON value |
| a `type` name | an interface with the type's members; `?` members optional or `null`; `Int` members `number`, or `bigint` beyond 2^53 | the same |

Limits:

- **One connection, one operation at a time.** Calls started together queue. Inside
  `transaction`, use the `tx` it passes; a call on the outer client from inside the
  callback waits for the transaction and so never finishes.
- A condition that is a plain object is always a set of operators, so `Decimal`,
  `Interval` and `Json` fields are compared with `{ equals: … }`, not a bare value.
- Unknown options, operators and fields are errors, not ignored. `take` and `skip` must
  be non-negative integers.
- A JSON number with a fraction is read as a double, so one with more than 17
  significant digits loses precision. JSON `null` stored in a `Json` field and SQL
  NULL both read as `null`; writing `null` stores SQL NULL.
- Composite unique keys are flat objects: `{ userId, postId }`.
- Fields named `AND`, `OR`, `NOT` or like an inherited object property (`constructor`,
  `toString`, `__proto__`, …) are refused by the generator and the runtime.
- Errors are `UnifiedDbError` with `code`: a database error (`Conflict`, `Constraint`,
  `Validation`) or `Transport`, `CommitUnknown`, `NotFound`, `Invalid`. `CommitUnknown`
  carries the `requestId` the commit was sent with.
- No connection pool and no reconnect: an adapter keeps one connection. Run under Node
  and Bun only.

## Editors

`udb lsp` serves the Language Server Protocol on standard input and output:
diagnostics from the same parser as `udb validate`, formatting from the same code as
`udb format`, completion, hover, go to definition and an outline. VS Code and Zed
packages, a tree-sitter grammar, their limits and what must be set before publishing are
in [editors/README.md](../editors/README.md). The parser stops at the first error, so
an editor shows one problem per file at a time.

### Routines as exports

Each function, procedure and action of the schema is a named export of the generated
file, called with the client first and the arguments by name:

```ts
import { createClient, orderTotal, payOrder, signIn } from "./unified_db_store.ts";

const db = await createClient(adapter);
await payOrder(db, { orderId: 100 });
const total = await orderTotal(db, { orderId: 100 }); // bigint | null
const customer = await signIn(db, { customerId: 1, token: "t" });
await db.transaction((tx) => payOrder(tx, { orderId: 101 }));
```

A routine without parameters takes the client alone. The choices made, each the smaller of
the options the design drew:

- **File layout: the one generated file per datasource stays.** Exports are added to
  `unified_db.ts`, or to `unified_db_<datasource>.ts` in a client of several, the file of
  the datasource that runs the routine. A tree of `./udb/models.ts`, `core.ts`, `logic.ts`
  was not made: `udb generate` owns and replaces exactly one file per datasource, and five
  files would hold the same text.
- **Models keep `db.order.create(…)`.** There is no `create(db, Order, …)`. A delegate
  carries its model's types; a second spelling of every model call would add surface and
  remove no round trip. Only routine calls changed.
- **`db.fn.name(…)` and `db.action.name(…)` remain, marked `@deprecated`.** They take the
  same values in order and call the export, so the two cannot drift. Nothing dates their
  removal.
- **A routine name the module cannot export is refused** by `udb generate` with a message:
  a JavaScript reserved word, or a name the generated file holds itself (`SCHEMA`,
  `UnifiedDb`, `createClient`, `connect`, `rt`, `REDIS_MODELS`). A reserved word cannot name
  a parameter either, as before.
- **Go keeps methods: `db.PayOrder(ctx, orderID)`.** Go has no named arguments, so the
  typed positional parameters of a method are already what the compiler checks, and a
  package-level `PayOrder` would share the package's one namespace with the generated model
  types. The Go client is unchanged and nothing in it is deprecated.

## Generated Go client

A `go` generator block writes a Go client for one `postgresql` datasource: see "Go client"
in [postgres.md](postgres.md).
