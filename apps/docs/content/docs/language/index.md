# Schema language

A `.udb` file declares the datasources an application uses, the models stored in each, who may reach which rows, and the logic that runs beside the data. This page covers what every file shares: its layout, imports, comments, the kinds of top-level block and the scalar types.

Experimental. The language may change without a compatibility promise.

```udb
datasource db {
  provider "postgresql"
  version  "17"
  url      env("DATABASE_URL")
}

/// Who wrote a post.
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
  address   Address?
  createdAt Timestamp @default(now()) @map("created_at")
  posts     Post[]

  @@map("users")
}

model Post {
  id       Int  @id
  authorId Uuid
  title    Text /// Shown in lists.
  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)
}

fn postsOf(authorId: Uuid): Int {
  return count(Post, { authorId: authorId })
}
```

`udb validate FILE` checks a file offline. The other commands are in the [CLI reference](/docs/cli).

## Pages

| Page | Covers |
| --- | --- |
| [Datasources and generators](/docs/language/datasources) | `datasource` blocks, several datasources in one schema, `generator` blocks, plugins and extensions |
| [Models](/docs/language/models) | models, fields, types, every field and model attribute, relations, graph edges, Redis models |
| [Access rules](/docs/language/access) | `role`, `auth`, `@@allow`, `policy`, `@deny`, and how the rules are enforced |
| [Functions](/docs/language/functions) | `fn`, `@procedure`, `@trigger`, `@action`, statements, built-in calls, what compiles to PL/pgSQL and to Redis Lua |
| [Paging, loops and batches](/docs/language/paging) | `@@paging`, `each`, `chunk`, `batch` |
| [Actions and the outbox](/docs/language/outbox) | actions that write Redis, `afterCommit`, the outbox and its delivery |
| [Cluster](/docs/language/cluster) | `cluster` blocks: server parameters, standbys, read routing, publications and subscriptions |

## Lexical rules

| Element | Rule |
| --- | --- |
| File size | at most 1 MiB |
| Names | ASCII letters, digits and `_`, not starting with a digit, at most 128 bytes |
| Strings | `"…"` on one line; the only escapes are `\"` and `\\` |
| Numbers | digits with an optional leading `-`, an optional fraction (`2.5`) and an optional exponent (`1e21`) |
| Comments | `//` to the end of the line |
| Doc comments | `///` to the end of the line |
| Statement ends | none are needed; inside a routine body a `;` after a statement is accepted |

White space and line breaks separate tokens and mean nothing else.

A `///` comment documents what it sits on: `///` lines right above a model, type, enum, field, enum value or routine, or a `///` comment at the end of its line. Editors show it on hover ([Editors](/docs/editors)). The parser reads it as a comment, so it does not change the schema.

## Top-level blocks

| Block | Form | Page |
| --- | --- | --- |
| `import` | `import { A, b } from "./file.udb"` | this page |
| `datasource` | `datasource name { provider "…" … }` | [Datasources](/docs/language/datasources) |
| `generator` | `generator name { output "…" … }` | [Datasources](/docs/language/datasources#generators) |
| `enum` | `enum Name { VALUE … }` | [Models](/docs/language/models#enums) |
| `type` | `type Name { field Type … }` | [Models](/docs/language/models#json-types) |
| `model` | `model Name { … }` or `model Name in source { … }` | [Models](/docs/language/models) |
| `role` | `role name` or `role name inherits a, b` | [Access](/docs/language/access#roles) |
| `auth` | `auth { name Type }` or `auth from Model { name = field }` | [Access](/docs/language/access#auth) |
| `policy` | `policy name on Model { roles … allow … }` | [Access](/docs/language/access#policy-blocks) |
| `fn` | `fn name(p: Type): Type { … }`, optionally after `@procedure`, `@trigger(…)` or `@action` | [Functions](/docs/language/functions) |
| `function`, `procedure`, `trigger`, `action` | the older keyword spellings of a routine; they still parse | [Functions](/docs/language/functions#keyword-forms) |

Blocks may come in any order: a model may name a model, type or enum declared further down, and a routine may call one declared after it.

A name is declared once in a file, whatever it names: a model and an enum cannot share a name, and neither can a model and a datasource. A scalar type name (`Int`, `Text`, …) cannot name a declaration. Anything that is not one of the blocks above is an error.

## Imports

```udb
import { nanoid, objectId } from "udb:crypto"

model Post {
  id  Text @id @default(nanoid())
  ref Text @default(objectId())
}
```

```udb
import { store } from "./sources.udb"
import { OrderStatus, Tier, Address, Specs } from "./types.udb"
import { customer, staff, admin, CustomerRole } from "./access.udb"
```

An import brings named declarations from another file. The path is a quoted string: a file path relative to the importing file, or a plugin built into `udb`, written `"udb:name"`.

What can be named: models, types, enums, roles, datasources, routines, and `auth` (the file's `auth` block). A name the file does not declare is an error at that name.

Each file is parsed on its own, so it must be valid alone. A declaration brings what it needs to stay valid, as if it were written in the importing file in its own file's order:

| Imported | Brings along |
| --- | --- |
| a model | the enums and types of its fields; the models its relations, edge ends and traversal fields reach, and theirs in turn; the roles its rules and `@deny` name; `auth` when a rule reads it; the functions its defaults and rules call; its datasource when the model is written `in source` |
| a type | the enums and types of its fields |
| a role | the roles it inherits |
| a routine | the routines it calls, each read from the file that declares it |
| `auth` | with `auth from Model`, the model and the roles its role column may hold |

Rules:

- A role no rule names is not brought along: import the roles clients run as by name.
- The same declaration reached through two imports is taken once. One brought along that the importing file also declares is refused at the import. Two different declarations of one name are refused.
- An imported `auth` and one declared in the importing file must be the same.
- A model written without `in` does not bring its file's datasource: it is placed in the importing schema's only one.
- Imports form no cycles, so models that refer to one another share a file.
- `generator` blocks of an imported file are ignored. Only the file given to a command generates.
- One parse reads at most 256 files and 16 MiB in all.
- An error inside an imported file is reported at the `import`, with the file's own line and column in the message.
- Schema text with no file location (text handed to the parser directly) can import only built-in plugins.

### Plugins

A plugin is an ordinary schema file that ships inside `udb`. One exists today.

| `udb:crypto` | Result |
| --- | --- |
| `nanoid(): Text` | 21 characters from `A-Z a-z 0-9 _ -`, from random bytes |
| `nanoidOf(size: Int): Text` | the same with `size` characters, 1 to 255; another size is refused when it runs |
| `objectId(): Text` | 24 hexadecimal characters: 4 bytes of seconds since 1970, then 8 random bytes |

`objectId` is laid out like MongoDB's ObjectId but is not one: MongoDB uses 5 random bytes and a 3-byte counter. The three functions call `randomBytes`, `toHex`, `hex`, `byteAt`, `substring` and `padStart`, which a routine on Redis may not call, so the plugin is for PostgreSQL. Its random bytes come from the `pgcrypto` extension, which a push installs ([Extensions](/docs/language/datasources#extensions)).

Any other `"udb:…"` path is refused: `there is no built-in plugin "udb:name"`.

## Scalar types

| Type | Meaning |
| --- | --- |
| `Bool` | true or false |
| `Int` | 64-bit integer |
| `Float` | double-precision number |
| `Decimal(p, s)` | decimal with `1 <= p <= 38` digits and `s <= p` after the point |
| `Text` | text |
| `Varchar(n)` | text of at most `n` characters, `n >= 1` |
| `Bytes` | bytes |
| `Uuid` | a UUID |
| `Timestamp` | a point in time with microseconds |
| `Timestamp(p)` | the same rounded by the database to `p` fractional-second digits, `0 <= p <= 5` |
| `Date` | a calendar date |
| `Time`, `Time(p)` | a time of day; `p` as for `Timestamp(p)` |
| `Interval` | a span of time |
| `Json` | JSON without a declared shape |
| `Vector(n)` | `n` floating point numbers for nearest-neighbour queries, `1 <= n <= 16000` |
| `File` | parsed, and refused by both PostgreSQL and Redis |

A field's type may also be an `enum` name, a `type` name (JSON with a declared shape), a list `T[]` or an optional `T?`. These are in [Models](/docs/language/models#field-types). What each type becomes in a database is in [PostgreSQL](/docs/postgresql) and [Redis](/docs/redis).

## One schema model

The parser turns a file and its imports into one schema model, the `Schema` value of the `udb-schema` crate. Every later step reads that model and never the text again:

- `udb push`, `udb diff` and `udb migrate` plan PostgreSQL statements and the Redis function library from it;
- `udb generate` writes the TypeScript, Go and Rust clients and the diagrams from it;
- `udb lsp` and `udb format` serve editors from the same parser.

With several datasources, each backend and each client is given its datasource's part of the model: its models, the routines over them, and of the shared enums, types, roles and `auth` values only those its models use.

### What a backend cannot honour is refused

A construct an engine cannot honour exactly is an error, never an approximation. One table in the code says what each provider supports, so the parser, the language server and every command refuse the same thing in the same words:

```text
schema.udb:2:7: model `A`: @@ttl is not supported on datasource `db` (postgresql)
schema.udb:2:7: model `A`: @@check is not supported on datasource `c` (redis)
```

An error names a line and a column where the parser knows one. The parser stops at the first error, so a file shows one problem at a time.

Two kinds of refusal carry no position today, only the name of what they are about:

- a rule about a routine as a whole, such as one that uses models of two datasources;
- what the PostgreSQL planner refuses when `udb validate` lowers the model, such as a `File` column.

```text
schema.udb:routine `f`: uses models of datasources `a` and `b`; a routine runs inside one database
schema.udb: A.f: File columns are not supported on PostgreSQL
```

## Limits

- The parser reports the first error only.
- There is no include path or package registry: an import is a relative file or a built-in plugin.
- A schema without a `datasource` block is accepted; the command run then picks the database ([Datasources](/docs/language/datasources#a-schema-without-a-datasource)).
