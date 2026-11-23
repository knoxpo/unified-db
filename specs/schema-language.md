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

model User {
  id        Uuid      @id @default(uuid())
  email     Text      @unique
  role      Role      @default(MEMBER)
  profile   Json?
  createdAt Timestamp @default(now()) @map("created_at")
  managerId Uuid?
  manager   User?     @relation("management", fields: [managerId], references: [id], onDelete: SetNull)
  reports   User[]    @relation("management")
  posts     Post[]

  @@map("users")
  @@index([role, createdAt])
}

model Post {
  id       Int  @id
  authorId Uuid
  title    Text
  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)

  @@namespace("blog")
  @@search(name: "post_text", fields: [title: 2.0])
}

model Follows {
  followerId Uuid
  followeeId Uuid

  @@id([followerId, followeeId])
  @@edge(from: User, fromFields: [followerId], to: User, toFields: [followeeId], onDelete: Cascade)
}
```

Comments start with `//`. Names are ASCII letters, digits and underscore, at most
128 bytes. A source file is at most 1 MiB.

| Type | Catalog type |
| --- | --- |
| `Bool`, `Int`, `Float`, `Text`, `Bytes`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval` | the same core type |
| `Decimal(p, s)` | decimal, `1 <= p <= 38`, `s <= p` |
| `Varchar(n)` | the `varchar_n` domain SQL's `VARCHAR(n)` produces |
| `Json` | JSON without a bound schema |
| `File` | object-storage file field without a named connection |
| an `enum` name | an enum type with those values |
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

| Model attribute | Meaning |
| --- | --- |
| `@@id([a, b])` | composite primary key |
| `@@unique([a, b])` | unique constraint |
| `@@index([a, b], name: "…", unique: true)` | ordered index; the default name is `<collection>_<columns>_idx` |
| `@@jsonIndex(field, "$.path", type: Int \| Text \| Bool, name: "…")` | JSON path index |
| `@@search(name: "…", fields: [a: 2.0, b], k1: …, b: …, analyzer: "…", stopWords: […])` | full-text index over `Text` fields |
| `@@edge(from: M, fromFields: […], to: M, toFields: […], onDelete: Restrict \| Cascade)` | makes the model a graph edge collection |
| `@@map("collection")`, `@@namespace("ns")` | collection name and namespace (default `public`) |
| `@@storage(MemoryOnly)` | memory-only collection (default durable) |
| `@@was("old_collection")` | the collection's earlier name in the same namespace |

A relation field holds no column. The side with `fields` owns the foreign key and is
`Model` or `Model?` (optional exactly when a key field is nullable). The other side
is a back-reference, `Model[]` or `Model?`, and needs exactly one matching owner.
Two relations between the same pair of models need distinct names.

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
- **Kept but not shown.** Check constraints, hidden fields, bound JSON schemas and
  search-index synonyms have no syntax. A push preserves them; a pull notes them.
- **No migration history.** A push compares the file with the live catalog. There is
  no ledger of applied migrations and no down migration.
- **Blocking.** Schema changes rewrite and revalidate affected rows inside the
  transaction. There are no online builds.
- Routines, triggers, grants, roles and policies are outside the language.

## Commands

```sh
unified-db schema validate schema.udb       # offline check
unified-db schema format schema.udb         # standard spacing; comments kept
unified-db schema lsp                       # language server for editors
unified-db schema pull [new-file.udb]       # live catalog to schema text
unified-db schema diff schema.udb           # what push would do
unified-db schema push schema.udb [--accept-data-loss] [--prune]
unified-db generate schema.udb --out src [--emit-ir]
```

`db-admin` has the same commands with an explicit client configuration:
`db-admin schema push CLIENT.json schema.udb`. Pull, diff and push need an
administrator session.

- **push** runs the whole plan in one transaction: new namespaces, index drops, new
  collections, one migration, new indexes. Any failure rolls all of it back. The plan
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

`generate --emit-ir` writes `schema.json`, the serialized `db_schema::Schema`: enums
and models, each model with its fields (scalar or relation), keys, indexes, search
indexes and edge definition. It is the contract between the language and every
generator. A client in any language can embed it and needs no other description of
the data; the Rust client does exactly that.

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

## Editors

`unified-db schema lsp` serves the Language Server Protocol on standard input and output:
diagnostics from the same parser as `schema validate`, formatting from the same code as
`schema format`, completion, hover, go to definition and an outline. VS Code and Zed
packages, a tree-sitter grammar, their limits and what must be set before publishing are
in [editors/README.md](../editors/README.md). The parser stops at the first error, so
an editor shows one problem per file at a time.

## Other languages

Not built. A TypeScript or Go client needs the wire protocol
([wire-protocol.md](wire-protocol.md)), a port of the `db-orm` runtime, and a
generator backend in `db-schema` reading the same schema model.
