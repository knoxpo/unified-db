# Datasources and generators

A `datasource` block names one database the schema is for: its engine, the server versions it may be applied to and the environment variable that holds its URL. A `generator` block names a client or a set of diagrams that `udb generate` writes.

```udb
// Who can sign in: PostgreSQL 17.
datasource identity {
  provider "postgresql"
  version  "17"
  url      env("IDENTITY_DATABASE_URL")
}

// The store itself: PostgreSQL 19 with the pgvector extension.
datasource store {
  provider "postgresql"
  version  "19"
  url      env("STORE_DATABASE_URL")
}

// Background tasks and caches: Redis 8. A model here is one hash per row, found by its key.
datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}
```

## Datasource keys

A datasource takes six keys, each at most once, in any order. Any other key is an error that lists these six.

| Key | Value | PostgreSQL | Redis |
| --- | --- | --- | --- |
| `provider` | `"postgresql"` or `"redis"` | required | required |
| `version` | major versions, comma separated: `"17, 19"` | 17 or later | 7 or later |
| `url` | `env("NAME")` | optional | optional |
| `rules` | `"database"`, `"client"` or `"both"` | optional, default `"database"` | refused |
| `outbox` | `"clock"` or `"counter"` | refused | optional, default `"clock"` |
| `cluster` | a `cluster { … }` block | optional | refused |

### provider

Required. There is no default engine: a datasource without `provider` is refused, and a name other than the two is an error that lists them.

```text
schema.udb:1:16: provider `mysql`: use "postgresql" or "redis"
```

### version

The major versions of the server the schema may be applied to. Each must be a whole number at or above the engine's floor: 17 for PostgreSQL, 7 for Redis.

```text
schema.udb:1:38: version `16`: list PostgreSQL major versions, 17 or later, such as "17, 19"
```

`udb push` and `udb diff` compare the list with the server they connect to, for both engines, and refuse another version before changing anything:

```text
the server is PostgreSQL 18; the schema's datasource `db` is for version 17, 19 only
```

Without `version`, any supported server is accepted.

### url

`url env("NAME")` names the environment variable that holds the connection URL. The URL itself cannot be written in the file: anything but `env("NAME")` is refused, so a password stays out of version control.

```text
schema.udb:1:38: write `url env("NAME")`: the URL is read from that environment variable
```

The variable's name is tooling's alone. It is never written to a generated client, a log or the Studio's browser.

### rules

Where the access rules of this datasource's models are enforced ([Access rules](/docs/language/access#where-rules-are-enforced)):

| Value | Meaning |
| --- | --- |
| `"database"` | PostgreSQL enforces them with roles, privileges and row security that `udb push` makes. The default |
| `"client"` | a push makes no roles, privileges or policies, and the generated clients apply the rules themselves |
| `"both"` | the database enforces them and the clients check them first |

A Redis datasource takes no `rules`: it has no access rules.

### outbox

On a Redis datasource: what version numbers the writes that actions queue for it carry, `"clock"` or `"counter"`. See [Actions and the outbox](/docs/language/outbox#versions). A PostgreSQL datasource takes no `outbox`.

### cluster

On a PostgreSQL datasource: what the server's replication should be. See [Cluster](/docs/language/cluster). A Redis datasource takes no `cluster`.

## A schema without a datasource

A schema may declare no datasource at all. Its models are then checked as PostgreSQL models, and the command that runs picks the database: `--url`, else the `DATABASE_URL` variable.

Two attributes need a Redis datasource and are refused without one: `@@ttl` and `@@paging`.

## Several datasources

A schema may declare any number of datasources, each its own database. `model Name in source` says which one holds a model.

```udb
datasource main {
  provider "postgresql"
  url      env("MAIN_DB")
  rules    "both"
}

datasource cache {
  provider "redis"
  version  "7, 8"
  url      env("CACHE_URL")
  outbox   "counter"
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

- With one datasource, a model written without `in` is in it. With several, every model names one:

  ```text
  schema.udb:3:7: model `A`: the schema has several datasources; write `model A in NAME`
  ```

- A model that names a datasource the schema does not declare is refused.
- Enums, types, roles and `auth` are in no datasource: all of them are shared. A `type` written with `in` is refused. Each database and each client is given only the ones its own models use.
- Two tables of one name are allowed when they are in different datasources. Within one datasource a table name is mapped once.
- With several datasources each one needs `url env("NAME")`: `DATABASE_URL` would name none of them in particular.
- A model may use only what its datasource supports ([what each provider takes](/docs/language/models#what-each-provider-takes)).

### Nothing crosses a datasource

No statement and no transaction spans two databases, so the schema refuses anything that would need one:

| Refused | Message says |
| --- | --- |
| a relation, edge end or traversal to a model of another datasource | `` `B` is in datasource `b`; a relation, edge or rule stays inside one datasource `` |
| a rule condition that reads a model of another datasource | the same |
| a function, procedure or trigger that uses models of two datasources | ``uses models of datasources `a` and `b`; a routine runs inside one database`` |

A plain column that holds another model's key is allowed. Nothing checks it:

```udb
// `customerId` is the id of the store's Customer. It is a plain column: the customer lives
// in another database, so no key can reach it and nothing checks it.
model Account in identity {
  id         Uuid      @id @default(uuid())
  email      Text      @unique
  customerId Int       @map("customer_id")
  createdAt  Timestamp @default(now()) @map("created_at")
  logins     Login[]

  @@map("accounts")
}
```

The one exception is an action. It runs in one PostgreSQL datasource and queues writes for a Redis one, which are made after the commit and outside it ([Actions and the outbox](/docs/language/outbox)).

### Importing datasources

A datasource can be named in an import, and importing a model written `in source` brings that datasource along. Two different datasources of one name are refused. `examples/store` keeps its three datasources in `sources.udb` and each model file starts with `import { store } from "./sources.udb"`.

### Commands

`udb validate`, `diff` and `push` cover every datasource in turn, each with its own connection, and print `-- datasource NAME` before each. A push that fails at a later datasource leaves the earlier ones applied. See the [CLI reference](/docs/cli).

## Generators

```udb
// A client of every datasource: unified_db_identity.ts, unified_db_store.ts and
// unified_db_tasks.ts, and unified_db.ts, which opens the three together.
// adapters: which drivers to write adapters for. They and runtime/ are written once and
// then belong to this project.
generator typescript {
  kind     "client"
  output   "./typescript"
  adapters "node-postgres, bun, node-redis"
}

// datasources: what this client holds. The Go client reads one PostgreSQL database.
generator go {
  kind        "client"
  output      "./go/store"
  package     "store"
  datasources "store"
}

// Diagrams of the whole schema. diagrams: which to draw (default: er, class, usecase, sequence).
generator mermaid {
  output "./diagrams"
}

generator drawio {
  output "./diagrams"
}
```

A generator is `generator name { key "value" … }`. Every value is a quoted string and every key is set at most once. `udb generate FILE` runs every block of the file; blocks of imported files are ignored.

| Key | Value | Applies to |
| --- | --- | --- |
| `output` | a directory, relative to the schema file. Required | all |
| `provider` | `"typescript"`, `"go"`, `"mermaid"` or `"drawio"`. Defaults to the block's name | all |
| `kind` | `"client"` or `"diagram"`. Optional; the provider must be of that kind | all |
| `datasources` | the datasources whose models the client holds, comma separated: `"main, cache"`. All of them when absent | clients |
| `package` | the Go package name, or the Rust crate name. Default `db` | `go`, `rust` |
| `adapters` | the driver adapters to write, comma separated | `typescript` |
| `diagrams` | the diagrams to draw, comma separated. Default `er, class, usecase, sequence` | `mermaid`, `drawio` |

The parser checks `output`, that no key repeats, and `kind` against `provider`. It keeps every other key as an option without checking its name, so a misspelt key is not reported; `provider` and the options are checked when `udb generate` runs.

```text
schema.udb:2:1: a client generator's provider is typescript, go, rust; `mermaid` is not one
schema.udb: unknown generator provider `x`; use go, rust, typescript, mermaid or drawio
```

### Clients

| Provider | Writes | Notes |
| --- | --- | --- |
| `typescript` | for one datasource, `unified_db.ts`. For several, `unified_db_NAME.ts` each and a `unified_db.ts` that opens them together | also `runtime/` and `adapters/`, written once |
| `go` | a client of one datasource, PostgreSQL or Redis | with several datasources in the schema, name one with `datasources "NAME"` |

`adapters` takes `node-postgres`, `bun`, `postgres-js` and `node-redis`. Without it, a client that holds a PostgreSQL datasource gets `node-postgres`, `bun` and `postgres-js`, and one that holds a Redis datasource gets `node-redis`. An unknown name is refused by `udb generate`.

The clients themselves are described in [Clients](/docs/clients), [TypeScript](/docs/clients/typescript) and [Go](/docs/clients/go).

### Diagrams

| Provider | Writes |
| --- | --- |
| `mermaid` | one `.mmd` file per diagram |
| `drawio` | `schema.drawio`, with a page per diagram |

`diagrams` takes `er`, `class`, `usecase` and `sequence`. A diagram draws the whole schema, so `datasources` on a diagram generator is refused by `udb generate`.

## Extensions

The language has no `extensions` key. A push installs a PostgreSQL extension when the schema uses what needs it, with `CREATE EXTENSION IF NOT EXISTS`, and fails with PostgreSQL's own message when the server does not have it:

| Extension | Installed when |
| --- | --- |
| `vector` (pgvector) | a model has a `Vector(n)` column |
| `citus` | a model has `@@shard` |
| `pgcrypto` | a routine calls `randomBytes`, as the `udb:crypto` plugin does |

Plugins are schema files built into `udb` and are imported, not configured: see [Plugins](/docs/language#plugins).

## Limits

- A generator's option names are not checked by the parser.
- The Go client holds one datasource; a schema with several needs one `go` generator per datasource it wants.
- The embedded schema model of a generated client carries its datasource's provider, versions and `rules`, never the URL variable.
