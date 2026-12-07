# Schema files on PostgreSQL

Status: experimental. `udb` (crate `crates/udb-pg`) pushes a `.udb` schema file onto
PostgreSQL 17 or later, and the TypeScript client runs the generated client against it. The
native engine is unchanged and remains the other target of the same schema language.

## Commands

```
udb validate FILE          check a schema file for PostgreSQL, offline
udb format FILE            standard spacing
udb lsp                    language server
udb info --url URL         server version; whether the vector extension is available
udb diff FILE --url URL    print the SQL push would run
udb push FILE --url URL [--accept-data-loss] [--prune]
```

The URL may also come from `DATABASE_URL`. A push runs in one transaction and records the
SQL and the schema text in `public._udb_migrations`. Each statement is sent alone, so text
from a schema file cannot add a second command. Servers older than 17 are refused. TLS is
used when the server offers it, verified against the system's root certificates.

Generated clients come from the existing `unified-db generate`; the output is the same for
both targets.

## Mapping

| Schema file | PostgreSQL |
|---|---|
| `Int`, `Float`, `Bool`, `Text`, `Varchar(n)`, `Bytes`, `Uuid` | `bigint`, `double precision`, `boolean`, `text`, `character varying(n)`, `bytea`, `uuid` |
| `Decimal(p, s)` | `numeric(p,s)` |
| `Timestamp`, `Timestamp(p)` | `timestamp with time zone`, with precision |
| `Date`, `Time`, `Time(p)`, `Interval` | `date`, `time without time zone`, `interval` |
| `Json`, a declared `type`, lists of a declared `type` | `jsonb` |
| a declared `type` | also a `CHECK` that the value has the declared shape |
| `T[]` | `T[]`; nested lists are the same PostgreSQL type |
| `enum` | `CREATE TYPE ... AS ENUM` in `public` |
| `@default(uuid())`, `@default(now())`, literal | column `DEFAULT` |
| `@relation`, `@@edge` | foreign keys with `ON DELETE` |
| `@unique`, `@@unique`, `@@index` | unique and plain indexes |
| `@@check` | `CHECK`, text passed as written |
| `@@jsonIndex` | index on `JSON_VALUE(column, path RETURNING type)` |
| `@@search` | GIN index on a weighted `tsvector` expression |
| `Vector(n)` | `vector(n)` of the pgvector extension, which the push creates |
| `@@vectorIndex(field, metric: cosine \| l2 \| ip, name: "…")` | HNSW index with the metric's operator class |
| `@@namespace` | schema |
| `@@storage(MemoryOnly)` | `UNLOGGED` table |
| `@was`, `@@was` | `RENAME COLUMN`, `RENAME TO` |

## Differences from the native engine

- Rejected, not approximated: `File` columns, `Unsupported(...)` types, and `@@search` with `k1`, `b`, stop words, typo tolerance, prefix, ranking, distinct,
  snippets or sort settings. Facets are accepted; they need nothing from the index.
- `@@storage(MemoryOnly)` is an `UNLOGGED` table, a weaker promise than the native engine's:
  rows skip the write-ahead log, are emptied after a crash and are not replicated, but they
  are written to data files on disk. Chosen by the owner on 2026-12-08. A logged table cannot
  hold a foreign key to an unlogged one; PostgreSQL refuses such a push.
- Search ranks with `ts_rank`, not BM25. Field weights become classes A to D, so at most four
  distinct weights. The analyzer `x_vN` is the text search configuration `x`; `unicode_v1`
  is `simple`. The query text is PostgreSQL's web search syntax.
- Graph traversal is a recursive query over the edge table, at most eight hops, nearest
  records first.
- A transaction is `REPEATABLE READ`; a write conflict is the error `Conflict`.
- A sum over an `Int` field is read back as an integer although PostgreSQL computes a numeric.
- Enum values can be added, in place. Removing or reordering them is refused.
- Every column type change needs `--accept-data-loss`, including widening ones.

## Not built

- `udb pull` (database to schema file) and migration files with a shadow database.
- Property graphs. PostgreSQL 19.0 answers `CREATE PROPERTY GRAPH` and `GRAPH_TABLE` with a
  syntax error, so traversal stays a recursive query on every version.
- Vector fields in the Rust client, in the editor grammars and `@@vectorIndex` completion, and in `unified-db` for the
  native engine, which refuses them.
- Go and Rust clients on PostgreSQL. MySQL. CockroachDB is untested.
- The TypeScript package is still private and unpublished.

## Vectors

PostgreSQL has no built-in vector type, in 17 or in 19.0; `Vector(n)` needs the pgvector
extension on the server. A push runs `CREATE EXTENSION IF NOT EXISTS "vector"` first; on a
server without it PostgreSQL refuses (`extension "vector" is not available`) and nothing is
applied. `udb info` says whether it is available. `n` is 1 to 16000; pgvector's HNSW index
takes at most 2000 dimensions and refuses more itself.

The TypeScript client reads and writes a vector as `number[]` and adds
`db.model.nearest(field, vector, { limit, metric?, where? })`, which returns records nearest
first with their distance (`cosine` by default, `l2`, or `ip` as negative inner product).
Records without a vector are never returned.

## Evidence

Run on 2026-12-08 against `postgres:17-alpine` (17.10) in Docker:

- `UDB_PG_URL=... cargo test -p udb-pg`: the three demo schemas push and then plan nothing, their memory-only
  models as unlogged tables; renames keep rows; data loss is reported; a statement
  carrying a second command is refused; twelve wrongly shaped JSON documents are refused.
  Without `UDB_PG_URL` these tests print a notice and do nothing.
- `UDB_PG_URL=... node --test test/client.test.ts` in `clients/typescript`, on a database
  that `udb push crates/db-orm/src/shop.udb` created: the generated client's end-to-end test
  passes. CI does not start PostgreSQL, so neither runs there.

Also run on 2026-12-08, against `postgres:19-alpine` (19.0), `pgvector/pgvector:pg17` and
`pgvector/pgvector:pg19` (pgvector 0.8.7):

- The `udb-pg` tests and the generated client's end-to-end test pass on 19.0.
- `UDB_PGVECTOR_URL=... cargo test -p udb-pg` on pgvector 19: a vector schema pushes, plans
  nothing afterwards, answers a nearest-neighbor query, refuses a wrong dimension, and a
  metric change rebuilds only the index. On plain 19.0 the same push is refused and leaves
  no table.
- `UDB_PGVECTOR_URL=... node --test test/vector.test.ts` passes on pgvector 17 and 19.
- Not run: PostgreSQL 18, a remote server over TLS, CockroachDB, an index over real data
  sizes.
