# Schema language, migrations and generated clients

Experimental. The language, the schema model JSON and the generated client API may
change without a compatibility promise.

One schema file describes collections, relations, graph edges and indexes. The
`unified-db` binary checks it, makes a database match it, and generates a typed
client from it. The crates are `db-schema` (language, model, planner, generators),
`db-orm` (client runtime) and the commands in `db-admin`.

```
schema.udb ──parse──▶ schema model ──plan against live catalog──▶ one transaction of wire operations
                           │
                           └──generate──▶ typed client ──▶ db-orm runtime ──▶ native protocol
```

Nothing here adds a second data path. A push is ordinary wire operations
(`NamespaceCreate`, `CreateTable`, `ApplyMigration`, index operations) and a client
sends parameterized SQL and native operations, so authorization, row policies,
constraints, provenance and index maintenance are the core's.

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
  @@search(name: "post_text", fields: [title: 2.0], facets: [authorId], sort: [id: Desc], typo: true)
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
(`ReachUserFollowing` in Go, `db.user.reach("following", …)` in TypeScript). An edge between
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
PostgreSQL keeps keys unique within a piece. A `MemoryOnly` model cannot be partitioned. The
native engine refuses the attribute. Changing how a pushed table is split, or changing or
removing a list or hash piece, would move rows, and a push refuses it.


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
- The native engine refuses the attribute.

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
- The native engine refuses the attribute.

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
- PostgreSQL only (see `specs/postgres.md`, Access); the native engine refuses schemas with
  roles or rules, its grants being managed through its admin interface.

Comments start with `//`. A `///` comment documents what it sits on: `///` lines right
above a model, type, enum, field, enum value or routine, or a `///` comment at the end of
its line. Editors show it on hover; it does not change the schema. Names are ASCII letters,
digits and underscore, at most 128 bytes. A source file is at most 1 MiB.

| Type | Catalog type |
| --- | --- |
| `Bool`, `Int`, `Float`, `Text`, `Bytes`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval` | the same core type |
| `Decimal(p, s)` | decimal, `1 <= p <= 38`, `s <= p` |
| `Varchar(n)` | the `varchar_n` domain SQL's `VARCHAR(n)` produces |
| `Vector(n)` | `n` numbers for nearest-neighbor queries; PostgreSQL only (see `specs/postgres.md`), the native engine refuses it |
| `Timestamp(p)`, `Time(p)` | the `timestamp_p` / `time_p` domain SQL's `TIMESTAMP(p)` / `TIME(p)` produces, `0 <= p <= 5`: the database rounds every assigned value to p fractional-second digits |
| `Json` | JSON without a bound schema |
| `File` | object-storage file field without a named connection |
| an `enum` name | an enum type with those values |
| a `type` name | `Json` bound to the JSON schema of that type |
| `T[]` | array of `T` |
| `T?` | nullable |
| `Unsupported("…")` | any other catalog type, carried verbatim as its JSON form |

| Field attribute | Meaning |
| --- | --- |
| `@id` | single-field primary key |
| `@unique` | unique constraint on the field |
| `@default(uuid() \| now() \| literal)` | value a generated client supplies on create |
| `@map("column")` | column name when it differs from the field name |
| `@was("old_column")` | the column's earlier name; plans a rename instead of add and drop |
| `@relation(["name",] fields: […], references: […], onDelete: Restrict \| Cascade \| SetNull)` | foreign key on this model |
| `@edge(from \| to, fields: […], references: […], onDelete: Restrict \| Cascade)` | an end of an edge model (see Edges) |
| `@edge(Edge.end)` on a `Model[]` field | a traversal: the records one edge away, walking towards that end |
| `@deny(read \| update, roles)` | those roles may not read or change this column (see Access) |

| Model attribute | Meaning |
| --- | --- |
| `@@id([a, b])` | composite primary key |
| `@@unique([a, b])` | unique constraint |
| `@@index([a, b], name: "…", unique: true)` | ordered index; the default name is `<collection>_<columns>_idx` |
| `@@jsonIndex(field, "$.path", type: Int \| Text \| Bool, name: "…")` | JSON path index |
| `@@vectorIndex(field, metric: cosine \| l2 \| ip, name: "…")` | nearest-neighbor index over a `Vector` field; PostgreSQL only |
| `@@search(name: "…", fields: [a: 2.0, b], k1: …, b: …, analyzer: "…", stopWords: […], …)` | full-text index over `Text` fields; query-time arguments below |
| `@@map("collection")`, `@@namespace("ns")` | collection name and namespace (default `public`) |
| `@@check("age >= 0")` | a condition every row satisfies, as SQL over the column names; repeatable |
| `@@storage(MemoryOnly)` | memory-only collection (default durable) |
| `@@partition(range: f, every: day \| month \| year, ahead: n, keep: n)`, `(list: f, values: [g: ["v", …]])`, `(hash: f, count: n)` | the collection is stored in pieces by one field; PostgreSQL only (see Partitions) |
| `@@tenant` | one copy of the collection per tenant; PostgreSQL only (see Tenants) |
| `@@ttl(seconds)` | a row is removed that long after it was last written; a model in a `redis` datasource only (see [redis.md](redis.md)) |
| `@@shard(key: f)`, `@@shard(reference)` | a distributed or reference table on a Citus cluster; PostgreSQL with Citus only (see Shards) |
| `@@allow(ops, roles, where: …, check: …)` | lets roles at rows; repeatable; PostgreSQL only (see Access) |
| `@@was("old_collection")` | the collection's earlier name in the same namespace |

A relation field holds no column. The side with `fields` owns the foreign key and is
`Model` or `Model?` (optional exactly when a key field is nullable). The other side
is a back-reference, `Model[]` or `Model?`, and needs exactly one matching owner.
Two relations between the same pair of models need distinct names.

### JSON types

A `type` block declares the shape of a JSON value. A model field of that type, or of
a list of it (`Address[]`), is one `Json` column bound to the JSON schema the type
denotes, and the core checks every write and every stored row against it.

- A type holds fields only: `Bool`, `Int`, `Float`, `Text`, `Json`, enums, other types,
  and lists of those. A member may carry bounds the database checks: `@min(n)` and
  `@max(n)` on `Int` and `Float` (inclusive), `@minItems(n)` and `@maxItems(n)` on a
  list. No other attributes. Anything else (`Uuid`, `Timestamp`, `Decimal`, …)
  is refused, because the core's JSON schema subset cannot check it.
- A member marked `?` may be absent or `null`. Every other member is required.
- Members the type does not declare are rejected (`additionalProperties: false`).
- Types may nest up to 8 deep and may not refer to themselves.
- Changing a type is a column type change: the push succeeds only if every stored
  value already fits the new shape. Adding an optional member always fits; adding a
  required one does not while rows exist.
- Plain `Json` stays unchecked and leaves a schema bound by other means alone.
- `@@jsonIndex` works on a field of a declared type.

### Search settings

Further `@@search` arguments set how structured search requests use the index. They
are query-time only: changing them updates the index in place (`UpdateSearchSettings`)
and never rebuilds postings.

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
switches have no syntax; a push keeps whatever the database holds for them.

### Rules enforced, not approximated

- Every model needs a primary key of non-null fields.
- `references` must be the target's primary key or a unique set, with matching types.
- Related models must share a storage policy. Updates of a referenced key are always
  restricted by the core, so there is no `onUpdate`.
- Unknown attributes, arguments and types are errors with a line and column.
- SQL folds unquoted identifiers to lower case. A model named `Post` is the collection
  `"Post"` in SQL; map it with `@@map("posts")` for unquoted use. Generated clients
  always quote.

### Limits

- **Defaults are client-side.** The catalog stores no column defaults. `@default`
  is applied by generated clients on create; rows inserted through raw SQL or another
  writer do not get it. On push, a literal or `now()` default only backfills existing
  rows when a required field is added.
- **No value conversion.** A changed field type is sent with the stored values
  unchanged and the core revalidates every row, so the change succeeds only if every
  stored value already fits (widening an enum, `Text` to a long enough `Varchar`).
  The one exception is a change of `Timestamp` or `Time` precision, where the core
  rounds the stored values and fails the push if two rows round onto one key.
- **Checks are written, not read.** `@@check` names columns the way SQL does, so a
  mixed-case column is quoted inside the string. A file that declares at least one
  check owns the collection's checks and replaces them; the stored rows must satisfy
  the new ones. A file that declares none leaves existing checks alone, and a pull
  notes them instead of printing them.
- **Kept but not shown.** Hidden fields and search-index synonyms and related fields
  have no syntax. A push preserves them; a pull notes them.
- **Pulled types are renamed.** `schema pull` turns a bound JSON schema back into
  `type` blocks named after the collection and field (`CustomerAddress`), with members
  in name order; the original type names are not stored. A schema the language cannot
  say exactly stays `Unsupported("…")` and pushes back unchanged.
- **Types are checked by the database, not the client.** Generated clients give a
  declared type a struct or interface, but only the database refuses a value of the
  wrong shape. Both clients filter on Bool, Int, Float, Text and enum members, also
  through nested types: `Geo::lat(Contact::home(profile::contact())).gte(48.5)` in
  Rust, `where: { contact: { member: { home: { lat: { gte: 48.5 } } } } }` in
  TypeScript. List and free `Json` members have no member filter.
- **Storage.** A collection is durable unless it says `@@storage(MemoryOnly)`. The
  policy of an existing collection cannot change.
- **History is a record, not a script.** A push compares the file with the live
  catalog and records itself in the `_schema_migrations` collection, in the same
  transaction: time, the changes, whether data was discarded, and the schema text.
  `schema rollback` pushes the schema recorded before the latest entry, pruning what
  was added since. It restores structure only; dropped values are gone. There are no
  hand-written up or down migrations, and pushes made before this, or by another tool,
  are not in the record.
- **Blocking.** Schema changes rewrite and revalidate affected rows inside the
  transaction. There are no online builds.
- Roles, rules and column denials are in the language (see Access), as are routines and
  triggers (see Routines), for PostgreSQL only. Restrictive policies, forced row security
  and logins per end user are not.

## Routines

Functions, procedures and triggers are written in the schema file in a small typed language
with braces. It is not SQL: names are the file's model and field names, values are checked
against the schema, and every mistake is a parse error with a line and column, so the editor
shows it through the language server. `udb push` compiles routines to PL/pgSQL
([postgres.md](postgres.md)); the native engine refuses a schema that has any.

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
| Statements | `let x = e`, `let x: Type = e`, `let r = one(Model where c)`, `x = e`, `new.field = e`, `if (c) { } else if (c) { } else { }`, `for (r in Model where c) { }`, `for (i in a..b) { }` (Int from `a` up to, not including, `b`), `return e`, `return`, `raise "message"`, `insert Model { f: e, … }`, `update Model set { f: e, … } where c`, `delete Model where c`, `procedure(args)` |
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
SQL, overloads, statement-level triggers. Semantics are PostgreSQL's, including null
handling and integer division.

Formatting keeps a routine's text exactly as written, comments included.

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

Both engines check it. Clients: TypeScript `[key: string]: …` (the union of the line's
type and the fields' types, as TypeScript requires), Go a `Key map[string]string` field
whose JSON methods merge it with the fields and read each field from its exact key, Rust a
`key: BTreeMap<String, String>` field.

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

`provider` defaults to the block's name: `typescript`, `go` or `rust` for a client, `mermaid`
or `drawio` for diagrams (below). `output` is a
directory relative to the schema file. Other keys are options; `package` names the Go
package (default `db`). `udb generate FILE` runs every block. Generators and routines are
not part of the schema model that generated clients embed.

`kind` says what a generator makes: `"client"` (provider `typescript`, `go` or `rust`) or
`"diagram"` (provider `mermaid` or `drawio`). A provider of the other kind is refused.
Without `kind`, the provider says.

`datasources "main, cache"` names the datasources whose models a client holds; all of them
when absent.

- A TypeScript client of one datasource is `unified_db.ts`. Of several, it is
  `unified_db_<datasource>.ts` each and a `unified_db.ts` whose
  `createClient({ main: adapter, cache: adapter })` opens them together and returns
  `{ main, cache, close() }`. A redis datasource's client is a key-value one
  ([redis.md](redis.md)); `runtime/kv.ts` and the `node-redis` adapter are written with it.
- A Go or Rust client reads one `postgresql` datasource; with several in the schema, name it.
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
[--diagrams LIST]` and `unified-db generate FILE --out DIR --lang mermaid|drawio
[--diagrams LIST]` write them without a block. Only a file whose first line carries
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

A schema without one is as before: the command run picks the database.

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
  A plain column holding another model's key is allowed; nothing checks it.
- A model may use only what its datasource supports. One table says what each provider
  takes, so the parser, the language server and every command refuse the same thing in the
  same words: `model `Session`: @@index is not supported on datasource `cache` (redis)`.
  `@@ttl` is refused on PostgreSQL; a redis model takes what [redis.md](redis.md) lists.
- Two tables of one name are allowed when they are in different datasources.
- Imports: importing a model written `in source` brings that datasource along, and a
  datasource can be named in an import. Two different datasources of one name are refused.
  A model written without `in` does not bring its file's datasource: it is placed in the
  importing schema's only one.
- With several datasources each needs `url env("NAME")`; `DATABASE_URL` names none of them.
- The schema model a client embeds carries one datasource: a client is generated per
  datasource (see Generators).
- The native engine takes a schema with at most one datasource, and not a redis one.

## Commands

A schema with several datasources: `udb validate`, `diff`, `push`, `partitions` and `advise`
cover each `postgresql` datasource in turn, each with its own connection, transaction and
migration history, printing `-- datasource NAME` before each. `--datasource NAME` picks one;
`--url` needs it. A push that fails at a later datasource leaves the earlier ones applied.
`udb validate` also checks the redis models; nothing is ever pushed to Redis.

```sh
unified-db schema validate schema.udb       # offline check
unified-db schema format schema.udb         # standard spacing; comments kept
unified-db schema lsp                       # language server for editors
unified-db schema pull [new-file.udb]       # live catalog to schema text
unified-db schema diff schema.udb           # what push would do
unified-db schema push schema.udb [--accept-data-loss] [--prune]
unified-db schema history                   # recorded pushes, oldest first
unified-db schema rollback [--accept-data-loss]  # push the schema before the latest push
unified-db generate schema.udb --out src [--lang rust|typescript] [--emit-ir]
unified-db generate schema.udb --out docs --lang mermaid|drawio [--diagrams er,class,usecase,sequence]
```

`db-admin` has the same commands with an explicit client configuration:
`db-admin schema push CLIENT.json schema.udb`. Pull, diff and push need an
administrator session.

- **push** runs the whole plan in one transaction: new namespaces, index drops, new
  collections, one migration, new indexes, search settings. Any failure rolls all of it back. The plan
  carries the catalog epochs it was made against; a concurrent catalog change fails it
  with a conflict, and the push is rerun. The commit's request ID is printed first. A
  lost commit response is reconciled with `db-admin outcome`; it is never replayed
  automatically.
- **diff** runs the same transaction and rolls it back, so it reports the real result,
  including errors the engine would raise.
- Dropping a field or collection is refused without `--accept-data-loss`.
- Collections the file does not declare are left alone unless `--prune`.
- **pull** derives relation field and enum names, and cannot recover client-side
  defaults. It refuses to overwrite an existing file.

## Schema model (IR)

`generate --emit-ir` writes `schema.json`, the serialized `db_schema::Schema`: enums,
JSON types and models, each model with its fields (scalar or relation), keys, indexes, search
indexes and edge definition. It is the contract between the language and every
generator. A client in any language can embed it and needs no other description of
the data; the Rust and TypeScript clients do exactly that.

## Generated Rust client

`generate` writes `unified_db.rs`. Add it to a crate that depends on `db-orm` with
`mod unified_db;`.

```rust
use db_orm::typed::find;
use unified_db::{UnifiedDb, Role, post, user};

let mut db = UnifiedDb::connect(&client_config)?;
let ann = db.user().create(
    user::Create::new("ann@example.com".into())
        .role(Role::Admin)
        .create_posts(vec![post::Create::new(1, "Hello".into())]),
)?;
let authors = db.user().find_many(
    find()
        .filter(user::posts().some(post::title().contains("Hello")))
        .order_by(user::email().asc())
        .include(user::posts().include_with(find().order_by(post::id().desc()).take(10)))
        .take(20),
)?;
db.transaction(|db| {
    db.post().update(post::Unique::Id(1), post::Update::new().title("Hi".into()))?;
    db.user().delete(user::Unique::Email("old@example.com".into()))?;
    Ok(())
})?;
```

Per declared `type`: a plain struct, with `Option` for a `?` member. A model field of
that type is `JsonOf<Address>`, or `JsonOf<Vec<Address>>` for a list, which derefs to
the struct and is built with `.into()`. A JSON integer outside `i64` fails to decode.

Per model: a struct, typed field and relation handles, a `Unique` key enum, `Create`
and `Update` builders, and a delegate with `find_many`, `find_first`, `find_unique`,
`create`, `create_many`, `update`, `update_many`, `upsert`, `delete`, `delete_many`,
`count`, `aggregate`, `group_by`, plus `traverse` (edge models), `search` (models with
a search index) and `patch_json`. Conditions cover comparisons, `in_list`, null
tests, text matching, `and`/`or`/`not`, and relation conditions `some`, `every`,
`none`, `is`, `is_not`. Nested writes are `create_*`, `connect_*`, `disconnect_*` and
`delete_*` on the builders.

`db_orm::Orm` offers the same operations by model and field name for code that has
no generated types, with `select` and raw SQL (`query_raw`, `execute_raw`).

Behaviour to rely on:

- Values are always sent as parameters. Names come only from the schema model.
- Every write, including a single create, runs in an explicit transaction: the
  protocol returns only a receipt for a lone write, not its rows.
- Nested writes, `upsert`, `create_many` and reads with `include` each use one
  transaction. A read with `include` sees one snapshot.
- Conflicts are returned, not retried; false conflicts are expected, so retry in a new
  transaction. An unknown commit outcome is `OrmError::CommitUnknown` with the request
  ID and is never retried.
- A model struct always holds every scalar field; a relation field is `None` unless
  included. Field selection is available on the untyped API only.

Known costs, marked in the code:

- `include` reads the related rows of all parents with one query per relation level
  and applies a per-parent `take`/`skip` in memory.
- `create_many` sends one `INSERT` per record.
- `update_many`/`delete_many` with a relation condition first read the matching
  primary keys.
- A cursor pages by primary key only. `group_by` has no `HAVING`.
- `upsert` is a lookup followed by a create or an update in one transaction, because
  SQL's conflict target is the primary key only.

## Generated TypeScript client

`generate schema.udb --out src --lang typescript` writes `unified_db.ts`, regenerated each
time, and the runtime it runs on, `runtime/` (with the native-engine client in
`runtime/native.ts`), written once and then the project's own: nothing is installed, and the
files may be read and changed (see "Clients the project owns" in
[postgres.md](postgres.md)). Their source is [clients/typescript](../clients/typescript),
where they are tested. The runtime is TypeScript source that Node 22.18 or later and Bun run
directly; it needs `JSON.rawJSON` and `JSON.parse` source access for exact integers and
refuses to load without them.

```ts
import { SCHEMA, UnifiedDb } from "./unified_db.ts";
import { connect } from "./runtime/native.ts";

const db = new UnifiedDb(await connect("client.json", SCHEMA));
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
await db.transaction(async (tx) => {
  await tx.post.update({ where: { id: 1 }, data: { title: "Hi" } });
  await tx.user.delete({ where: { email: "old@example.com" } });
});
db.close();
```

It is a port of `db-orm` with the same operations, SQL and transaction rules; the
"behaviour to rely on" and "known costs" above apply unchanged. The API takes option
objects instead of builders. `db_orm::Orm` corresponds to the `Orm` class, which takes
the schema model JSON and model names.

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
| `File`, `Unsupported` | the wire value | the wire value |

Differences from the Rust client and limits:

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
- Errors are `UnifiedDbError` with `code`: a database error name (`Conflict`,
  `Constraint`, `Denied`, …) or `Transport`, `Protocol`, `CommitUnknown`, `NotFound`,
  `Invalid`. `CommitUnknown` and `Transport` carry `requestId`; `Client.outcome(id)`
  looks the receipt up.
- No connection pool, no reconnect, no browser support (it uses `node:tls`). Not run
  under Bun or Deno.

## Editors

`unified-db schema lsp` serves the Language Server Protocol on standard input and output:
diagnostics from the same parser as `schema validate`, formatting from the same code as
`schema format`, completion, hover, go to definition and an outline. VS Code and Zed
packages, a tree-sitter grammar, their limits and what must be set before publishing are
in [editors/README.md](../editors/README.md). The parser stops at the first error, so
an editor shows one problem per file at a time.

## Other languages

A Go client exists for PostgreSQL only (`udb generate`, see [postgres.md](postgres.md)). A
Go client for the native engine would need the wire protocol
([wire-protocol.md](wire-protocol.md)) and a port of the runtime.
