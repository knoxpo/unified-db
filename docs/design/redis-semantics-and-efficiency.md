# Design proposal: Redis semantics, loops and efficiency tracing

Status: **partly decided. No code has changed.** Written 2026-12-11 against
`main` = `705ae9c`, following `docs/REVIEW-2026-12-11.md` (risks 1, 2, 3, 5 and gap 7).
Section 10 (PostgreSQL replication and read replicas) was added the same day after a call
with Nayan, and reworked after a second call: the cluster is declared in the schema and
applied or verified by `udb push`.

Nayan walked through the document on 2026-12-11 and decided 1, 4 to 9, 11, 13, 15 to 17,
35 and three new ones, 42, 43 and 45. Each is marked **Decided** where it is discussed and in
section 8. Four questions were left open on purpose: 10, 18, 23 and the new 44. Every other
decision is still a recommendation waiting for an answer. The must-be-set-based form is a
block that names its datasource, `batch main { … }`; earlier drafts of this document wrote
it as a loop form, `for all (…)` and then `batch for (…)`.

The ask: Redis should have schema support at the level PostgreSQL has, loops should be
efficient, and a developer should be able to see what every routine, action and loop turns
into. No third engine before one relational and one in-memory engine both work properly.

Every section ends with **Decisions needed**. They are collected in section 8.

## 0. The proposal in one page

| # | Today | Proposed |
| --- | --- | --- |
| 1 | Redis is get/set by key, implemented in `clients/typescript/runtime/kv.ts`. 17 of 18 capability flags are false (`crates/udb-schema/src/caps.rs:63-82`). | The Rust planner lays out each redis model (rows, unique, indexes, sequences) and compiles every operation and routine to a **Redis Function** (Lua, Redis 7+), loaded by `udb push`. Clients call `FCALL`; they hold no storage logic. This is the same shape PostgreSQL has: Rust compiles, the server runs, the client calls. |
| 2 | A field is tagged JSON text, `{"Int":7}`, `"Null"` (`specs/redis.md:54-57`). PL/pgSQL re-creates that text by string concatenation (`crates/udb/src/logic.rs:677-712`). | Plain text per field, typed by the schema. Null is an absent field. A format marker per datasource. `udb push --reencode` converts rows in place. |
| 3 | A redis write is `MULTI`/`DEL`/`HSET`/`EXPIRE`. An action commits PostgreSQL, then the client writes Redis; a failure in between is permanent (`clients/typescript/runtime/orm.ts:573-582`). | One function call per redis operation, atomic with its indexes. Cross-engine writes go through an **outbox table** written in the action's transaction and drained in order with retry. At-least-once, never lost. Each redis row carries a version and refuses an older write. |
| 4 | `"redis"` / `"postgresql"` compared as strings at 27 places in 11 files; `caps::of` treats anything not redis as PostgreSQL (`caps.rs:88-93`). | A `Provider` enum parsed once, then `Dialect` and `Backend` traits with one directory per engine. No engine is a default: an unknown provider is a parse error and an unsupported construct is refused by name. A third engine is one directory plus one registry line. |
| 5 | `for (r in Model where c)` compiles to a PL/pgSQL row loop (`crates/udb/src/logic.rs:471-490`): N statements per N rows. | `batch main { … }`: a block that names its datasource; every loop in it must render set-based or is refused, and every model in it must belong to that datasource. Plain `for` keeps sequential meaning and is emitted as written (whether it is ever fused is open, decision 18). Loops over lists. Redis loops run inside one function. Every loop gets a cost class. |
| 6 | No way to see emitted SQL for a routine short of reading the database. No client query hook (review item 14). | `udb explain`: per routine and loop, the emitted SQL or Redis commands, round trips, cost class, and PostgreSQL generic plans. Statement tags map server logs back to `.udb` lines. A `trace` hook in clients. |
| 7 | One PostgreSQL server per datasource. No replica or server setting in the schema; a push sets no parameter; clients hold one connection; `udb stats` reads three columns about standbys (`crates/udb-schema/src/parse.rs:1597-1679`, `clients/typescript/runtime/postgres.ts:24-27`, `crates/udb/src/stats.rs:137-151`). | An opt-in `cluster { … }` block in the datasource: server and database parameters, synchronous mode, standbys, slots, publications and subscriptions. `udb push` and migrations apply what the connected role may apply and verify the rest, refusing on a mismatch; physical standbys are always verified. One cluster status reading for `udb stats`, the Studio and a typed call in generated clients. Read routing is compiled from the schema and executed by the generated client; a client never reads its own stale write. A datasource without `cluster` is unchanged. Section 10. |

One idea carries most of it: a **lowered plan** between the routine AST
(`crates/udb-schema/src/logic.rs`, `Stmt`/`Expr`) and engine text. Today the PostgreSQL
compiler walks the AST straight to PL/pgSQL (`crates/udb/src/logic.rs:418-660`). With a plan
in between, each engine renders the same plan, the loop optimiser works on it once, and
`udb explain` prints it. Sections 1, 4, 5 and 6 all hang off that one structure.

What this proposal deliberately leaves out is listed in section 7.

## 1. Redis semantics in the language

### 1.1 Where it is defined

Three options for "who decides what Redis commands a model operation is":

| Option | How | Verdict |
| --- | --- | --- |
| A. Server functions | Rust generates one Lua library per datasource. `udb push` runs `FUNCTION LOAD REPLACE`. Clients run `FCALL name keys… args…`. | **Decided 2026-12-11 (decision 1).** Mirrors PL/pgSQL. Atomic for free. A new client language needs only `FCALL` and the row decoder. |
| B. Embedded command plans | Rust emits a declarative plan into each generated client; each runtime interprets it with `WATCH`/`MULTI`. | One interpreter per client language (four planned), optimistic retry loops, more round trips. Works on servers without functions. |
| C. Today | Each runtime hand-writes the commands. | What the review found. |

With A, `clients/typescript/runtime/kv.ts` shrinks to "encode arguments, `FCALL`, decode
reply", and the Go redis client that `specs/redis.md:98-100` lists as not built becomes a
small file rather than a second implementation.

Costs of A, stated plainly:

- **Redis Cluster.** A function may only touch keys in one slot. Rows and their indexes
  must share a slot, so a model would have to live under one hash tag. Proposal: cluster is
  refused in this phase, with the reason. The schema already pins `version "7, 8"`
  (`crates/udb-schema/src/parse.rs:1685`), and nothing connects to a cluster today.
- **Hosting.** Functions need Redis 7.0 or Valkey. Some managed or compatible servers
  lack `FUNCTION`. **Open (decision 44): where Redis will run in production is not known
  yet**, so this has not been checked against a real host. A server without `FUNCTION` is
  refused by name at push (decision 43); running the same Lua through `EVALSHA` instead is
  possible later and is not proposed now.
- **Lua blocks the server** while it runs. Section 5.4 bounds loops for that reason.
- **Lua numbers are doubles.** Values travel as strings and are compared in an order-
  preserving encoding (1.3), never as Lua numbers. Arithmetic is covered in 1.6.

### 1.2 What a redis model takes

```
model Session in cache {
  id         Uuid       @id @default(uuid())
  token      Text       @unique
  customerId Int
  tier       Tier       @default("basic")
  createdAt  Timestamp  @default(now())
  seenAt     Timestamp?

  @@map("session")
  @@index([customerId])
  @@index([tier, createdAt])
  @@ttl(3600)
}

model Membership in cache {
  teamId Int
  userId Int
  role   Text

  @@id([teamId, userId])
  @@index([userId])
}
```

No new syntax here: these are attributes the parser already reads and `caps::check` refuses
for redis today. The change is that they become true for redis, each with an exact meaning.

| Construct | Redis structure | Notes |
| --- | --- | --- |
| Row | `HASH session:<key>`, one field per column | As today (`specs/redis.md:52-54`), new value encoding (section 2). |
| Composite `@@id` | `HASH membership:<k1>:<k2>` | In a composite key each text part escapes `%` and `:`. Single-field keys stay raw so existing keys keep their names. |
| `@unique`, `@@unique` | `HASH session@unique:token`, field = encoded value, value = primary key | Checked and written inside the same function as the row. |
| `@@index([a, b])` | `ZSET session@index:tier_createdAt`, all scores 0, member = `enc(a) enc(b) 0x00 key` | One structure serves equality, prefix, range and order through `ZRANGEBYLEX`. |
| `@default(literal)`, `now()`, `uuid()`, `autoincrement()` | Filled in the function: `TIME`; `INCR session@seq:id` | Lua has no secure randomness, so `uuid()` is built from 16 random bytes every client passes as an argument. That is the only thing a client contributes. |
| `@@ttl(n)` | `EXPIRE` on the row key, restarted by every write | As today. Interaction with indexes is in 1.4. |
| Enum columns | value checked in the function | Today checked in TypeScript only (`kv.ts:113-118`). |
| Relation between two redis models | forward: one `HGETALL` by key. Back-reference: the `@@index` on the foreign key, which becomes required | Enforced on write (parent must exist) and on delete (`Restrict`, `Cascade`, `SetNull`). **Decided (6): built after indexes and unique have settled**; refused by name until then. |
| `@was`, `@@was` | key `RENAME` / field `HSET`+`HDEL` during push | Section 2.3. |

Helper keys use `@` after the prefix (`session@index:…`). `@@map` is an ASCII identifier
with no `:` (`specs/redis.md:33`), so a helper key can never equal a row key of any model.

Still refused for redis, with the existing error shape
(`` model `X`: … is not supported on datasource `cache` (redis) ``):

- `@@check("…")`: it is raw SQL text. It can come to Redis only once checks are written in
  the routine expression language (review risk 1). Not in this proposal.
- `@@partition`, `@@tenant`, `@@shard`, `@@namespace`, `@@storage`, `@@search`,
  `@@vectorIndex`, `@@jsonIndex`, `Vector`, `File`, access rules.
- Triggers. Technically possible, since every write goes through a generated function, but
  a write by any other Redis client bypasses them. **Decided (5): deferred.**
- A relation or edge across datasources (unchanged, `caps.rs:178-188`).

### 1.3 The index encoding

Index members must sort as their values do, byte for byte, in every language. Defined once
in Rust, used by the Lua the planner emits:

| Type | Encoding in an index member |
| --- | --- |
| `Int`, `Timestamp`, `Date`, `Time` | 16 hex digits of the 64-bit value with the sign bit flipped |
| `Bool` | `0` / `1` |
| `Text`, `Varchar`, enum, `Uuid` | the text, with `0x00` and `0x01` escaped, ended by `0x00` |
| `Float`, `Decimal`, `Json`, `Bytes`, `Interval`, lists | **refused in an index** on redis for now |

This is exact for the full `Int` range. A sorted-set *score* would not be: scores are
doubles and lose integers past 2^53. That is why one lexicographic set is proposed instead
of the more common "set per value plus scored set per range".

Tradeoff: one key per index is a single large key. It cannot be spread over a cluster and
each write is O(log N). Acceptable for the cache and session workloads Redis is used for
here; it is the first thing to revisit if a model reaches tens of millions of rows.

### 1.4 TTL and indexes

Redis removes an expired row by itself and tells nobody. Its index and unique entries stay.
Three ways to stay exact:

| Option | Behaviour | Cost |
| --- | --- | --- |
| a. Refuse `@@index`/`@unique` on a `@@ttl` model | Exact, trivial | Loses the main use: "sessions of a customer". |
| **b. Check on read, repair as you go (recommended)** | A query function confirms each candidate row exists and removes entries whose row is gone. A unique check treats an entry whose row is gone as free. Results are always exact. | Dead entries linger until the next read touches them. A `count` over an index costs one `EXISTS` per entry, inside the server. |
| c. An expiry set, pruned at the start of every write | Bounded garbage | More moving parts in every write. |

A relation **to** a model with `@@ttl` is refused: the parent can vanish without the
`onDelete` action running, and that cannot be honoured exactly. A child with `@@ttl`
pointing at a parent without one is fine.

### 1.5 Queries

A query on a redis model must be answerable from the key or an index. The planner picks the
access path at compile time and refuses when there is none:

```
logic.udb:12:27: `Session.tier` has no index on datasource `cache` (redis);
  add `@@index([tier])` or query by `id`, `token`, `customerId`
```

| Query shape | Plan |
| --- | --- |
| `where key == v` | `HGETALL` |
| `where uniqueField == v` | `HGET …@unique:…`, then `HGETALL` |
| equality on an index prefix, optional range on the next field | `ZRANGEBYLEX` on that index |
| extra conditions on other fields | evaluated in the function over the rows the index returned (a *residual filter*; reported by `udb explain`) |
| order | index order only, forward or reverse |
| `limit`, cursor | yes |
| `count`, `exists`, `sum`/`min`/`max` | over the same access path |
| no usable key or index | refused |

Routine language, same forms as PostgreSQL (`specs/schema-language.md:413-414`):

```
function activeSessions(customerId: Int): Int {
  return count(Session where Session.customerId == customerId)
}

procedure signOutEverywhere(customerId: Int) {
  delete Session where Session.customerId == customerId
}
```

`udb explain signOutEverywhere` would print (section 6):

```
procedure signOutEverywhere  ->  FCALL udb_cache.signOutEverywhere   1 round trip, atomic
  logic.udb:8  delete Session where Session.customerId == customerId
    ZRANGEBYLEX session@index:customerId [<customerId>\x00 (<customerId>\x01   O(log N + M)
    per row (inside the function, M rows):
      HGET   session:<id> token tier createdAt
      HDEL   session@unique:token <token>
      ZREM   session@index:customerId …   ZREM session@index:tier_createdAt …
      UNLINK session:<id>
```

TypeScript surface, generated from the same plan so only answerable queries type-check:

```ts
await db.session.create({ token, customerId: 7 });            // defaults filled in Redis
await db.session.findUnique({ token });
await db.session.findMany({ where: { customerId: 7 }, take: 20 });
await db.session.update({ id }, { seenAt: now });
await db.session.count({ where: { tier: "gold" } });
await db.session.set(row); await db.session.get(id);          // kept: whole-row put and get
```

**Name resolution.** `delete SessionCache where token == token`
(`examples/store/logic.udb`, review risk 4) is accepted today for redis only, left side as
field and right side as parameter. Once redis conditions are general that special case
cannot stand. **Decided (4):** on every engine, when a bare name is both a field of the
queried model and a variable, it is an error asking for `Model.field`. This breaks that one
line in the example and its copies in tests.

### 1.6 Routines on Redis

`function` and `procedure` over redis models compile to functions in the same library.
`caps.rs:209-216` refuses them today. Two semantic points need pinning down, because
`specs/schema-language.md:433-434` defines routine semantics as "PostgreSQL's":

- **Integers.** `update RateLimit set { hits: hits + 1 }` compiles to `HINCRBY`, which is
  exact 64-bit and errors on overflow. Other integer arithmetic runs in Lua doubles; the
  emitted code raises `integer out of exact range` when an operand or result leaves
  ±2^53. Exact or an error, never a silently rounded value.
- **`raise` after a write.** Redis does not undo a script's earlier writes. A redis routine
  in which a `raise` (or a failing check) is reachable after a write is refused at that
  position, with advice to move checks first. PostgreSQL routines are unaffected.

### Decisions needed (1)

1. **Decided 2026-12-11: server functions (A).** Redis logic is Redis Functions. This rules
   out Redis Cluster and function-less hosts for now; see 44.
2. TTL with indexes: check-on-read (b), or refuse (a)?
3. Residual filters allowed, or must every condition be answered by an index?
4. **Decided 2026-12-11: yes.** `Model.field` is required when a name is ambiguous, on both
   engines (a breaking change).
5. **Decided 2026-12-11: deferred.** No triggers on redis models in this work.
6. **Decided 2026-12-11: after.** Redis relations come after indexes and unique have
   settled.
44. **Open.** Where will Redis run in production? Decision 1 needs Redis 7.0 or Valkey with
    `FUNCTION`, and a single server rather than a cluster. Until the host is named, the
    hosting cost in 1.1 is unchecked.

## 2. Row encoding

### 2.1 Format 2

The schema gives each field's type, so the stored value need not describe itself. One hash
per row as today; each field is plain text:

| Type | Stored as | Example |
| --- | --- | --- |
| null | the field is absent | |
| `Bool` | `0` / `1` | `1` |
| `Int` | decimal | `7` (works with `HINCRBY`) |
| `Float` | decimal; `inf`, `-inf`, `nan`. Readers accept any valid spelling | `0.0000001` or `1e-7` |
| `Decimal` | decimal text, scale kept | `12.50` |
| `Text`, `Varchar`, enum | the UTF-8 text | `gold` |
| `Uuid` | 36 lowercase characters | `0b5c…` |
| `Timestamp` | integer microseconds since the epoch, UTC | `1797000000000000` |
| `Date` / `Time` | `YYYY-MM-DD` / `HH:MM:SS.ffffff` | `2026-12-11` |
| `Interval` | ISO 8601 from months and microseconds | `P14MT3.5S` |
| `Bytes` | lowercase hex | `cafe01` |
| `Json` | JSON text | `{"a":1}` |
| lists | a JSON array of the element forms | `["a","b"]`, `[1,2]` |

A row always holds its key column, so an existing row is never an empty hash. Each row also
carries the version of 3.2 (decision 42); where it is kept is settled there.

**Decided 2026-12-11:** `Timestamp` is integer microseconds (7) and `Bytes` is lowercase hex
(8).

Compared with today: `HGET session:abc tier` returns `gold`, not `{"Text":"gold"}`.
`redis-cli`, another service, or a future Rust or Java client reads it with no udb code.
The Float exponent mismatch between PostgreSQL and JavaScript
(`specs/schema-language.md:486-488`) stops mattering because float text is no longer
compared byte for byte, and floats are not indexable.

The `tagged()` SQL in `crates/udb/src/logic.rs:677-712`, which builds 16-byte UUID arrays
with `generate_series`, is deleted: with the outbox (section 3) PostgreSQL hands over plain
`::text` values and the redis function encodes nothing.

Tradeoffs, accepted with those decisions:

- `Timestamp` as microseconds is exact, matches the TypeScript client's `bigint`
  (`clients/typescript/runtime/values.ts:69`) and sorts; it is not readable. RFC 3339 text
  is readable, but its fixed width covers years 0000 to 9999 only.
- `Bytes` as hex doubles the size. Raw bytes are natural to Redis but break adapters that
  decode replies as UTF-8 (node-redis does by default).
- Absent-as-null means `HGETALL` cannot distinguish "null" from "column added later".
  Both read as null, which is also what a new nullable column means in PostgreSQL.

### 2.2 Format marker

`udb push` writes one hash per datasource, `udb:meta`: `format` (2), a hash of the schema
part, the library version, and the push history that PostgreSQL keeps in its history table.
No per-row marker. A client checks `format` on connect and refuses a mismatch, which also
gives review risk 5 (unversioned embedded model) its first concrete check.

### 2.3 Push for a redis datasource

Today `diff`, `push` and `partitions` skip redis (`crates/udb/src/lib.rs:814-859`,
`specs/redis.md:62-63`). Proposed `udb push` steps for redis, using the existing RESP client
(`crates/udb/src/redis.rs`):

1. Version check against `INFO` (`version` is recorded and unchecked today).
2. Read `udb:meta`; diff the recorded schema against the file. Redis has no catalogue, so
   the recorded schema is the introspection.
3. Data steps in chunks by `SCAN`: backfill a new index, apply `@was` / `@@was`, re-encode,
   and delete a removed model's keys (only with `--accept-data-loss`, as for PostgreSQL).
4. `FUNCTION LOAD REPLACE` of the generated library. This step is atomic.
5. Write `udb:meta`.

**This cannot be one transaction.** `AGENTS.md` says a push runs in one transaction per
datasource. Redis cannot do that for keyspace-wide changes. **Decided 2026-12-11 (9):** the
redis push is a recorded, resumable sequence; each step is idempotent; an index being built
is marked in `udb:meta` and queries on it are refused until it is complete. `AGENTS.md` is
amended with a sentence saying so. The amendment is decided and not yet written: it lands
with the first change that implements the redis push (section 8, step 3), not before.

### 2.4 Moving existing data

`udb push --reencode`, per row, by a function so each row converts atomically and keeps its
TTL (fields are rewritten in place, the key is not deleted):

- A format-1 row is recognised without guessing: its key column holds the tagged form of
  the key in its own key name (`{"Text":"abc"}` under `session:abc`). A format-2 row holds
  `abc`. The two can never be equal, so the step is idempotent and can resume after a
  failure.
- Without `--reencode`, a push that finds format-1 rows refuses and says so. With
  `--accept-data-loss` instead, it deletes them, which is reasonable for pure caches such
  as `SessionCache` and `ProductCache` in `examples/store/tasks.udb`.

Deployment order: stop writers, push with `--reencode`, deploy clients with the new
runtime. A window where the new runtime reads both formats was considered and left out: the
only known data is this repository's examples and tests. **Open (10):** whether any live
Redis data exists in the old format has not been answered. If it does, this paragraph is
wrong and a dual-read window is needed.

### Decisions needed (2)

7. **Decided 2026-12-11: microseconds.**
8. **Decided 2026-12-11: hex.**
9. **Decided 2026-12-11: yes.** A redis push is recorded, resumable steps rather than one
   transaction, and `AGENTS.md` is amended to say so.
10. **Open.** Does any live Redis data exist in the old format? Recommendation unchanged:
    offline re-encoding only, unless the answer is yes, in which case a dual-read window is
    needed.

## 3. Atomicity

### 3.1 Inside Redis

Every model operation and every redis routine is one function call. Redis runs a function
without interleaving other commands, so a row, its unique entries and its index entries
change together. This replaces the `MULTI` of `DEL`/`HSET`/`EXPIRE` in `kv.ts:121-123`,
which covers one key and could not cover an index.

What it does not give: rollback (hence the `raise`-after-write rule in 1.6) and durability,
which is the server's persistence setting as before (`specs/redis.md:61`).

### 3.2 PostgreSQL and Redis together

Today (`specs/schema-language.md:468-482`): the action's PL/pgSQL appends each redis write
to a JSON array `_udb_ops` (`crates/udb/src/logic.rs:546-580`), returns it with the result,
and the client applies the list after commit (`orm.ts:573-582`; Go:
`crates/udb/src/runtime.go:544-560`). If the process dies or Redis is down between commit
and the last write, the write is gone for good.

**Decided 2026-12-11 (11):** a transactional outbox.

```
            one PostgreSQL transaction                    after commit
┌───────────────────────────────────────────────┐   ┌───────────────────────────┐
│ action body: reads, writes                    │   │ drain: take pending rows  │
│ redis writes -> INSERT INTO udb.outbox (…)    │-->│ in order, FCALL each,     │
│ COMMIT                                        │   │ delete the outbox rows    │
└───────────────────────────────────────────────┘   └───────────────────────────┘
```

- `udb push` creates `udb.outbox` (id, datasource, model, operation, key, values as text,
  attempts, last error, created at) in each PostgreSQL datasource whose actions write redis.
- The action inserts outbox rows instead of building `_udb_ops`. They commit or roll back
  with everything else in the action.
- **Drain** is one routine, used by two callers: the client right after its commit (so the
  usual latency stays about what it is now), and `udb outbox drain [--watch]` for whatever a
  dead client left behind. Drain takes a per-datasource advisory lock, reads pending rows in
  id order, holds back rows newer than the oldest transaction still in flight, applies each
  by `FCALL`, and deletes them.
- A failed apply records the error and attempt count and stops at that row, so order is
  kept. `udb outbox status` lists what is stuck. Nothing is dropped silently.
- Only idempotent writes may be queued: `set` of a whole row and `delete` by key, which is
  exactly what an action allows today. Applying one twice is harmless, so at-least-once
  delivery is safe.

Guarantee: **if PostgreSQL commits, every queued redis write is eventually made, in order.**
Not guaranteed: that a reader never sees PostgreSQL's new state with Redis's old one. That
window remains and is unavoidable without two-phase commit, which Redis does not have.

The ordering gap: two concurrent actions that write the same redis key and share no
PostgreSQL row lock can commit in one order and receive outbox ids in the other. Holding
back behind in-flight transactions narrows it and does not close it.

**Decided 2026-12-11 (42): a per-row version in Redis that rejects older writes, built with
the outbox from the start, not added later.** The outbox does not ship without it.

- Every queued write carries a version. The redis function applies it only when that
  version is newer than the one the row holds, and otherwise does nothing and says so in
  its reply. The outcome for a key is then the same whatever order the writes arrive in,
  and applying one twice is still harmless.
- A queued `delete` must leave the version behind. Without that, an older `set` arriving
  after the delete would bring the row back.
- Not settled by the decision, and to be fixed by the failing tests section 9 asks for:
  what the version is taken from (the outbox id is the obvious candidate; it makes "newest"
  mean highest id, which is not always last commit), where the row keeps it, how long a
  delete's version is kept and how that meets `@@ttl`, and what a direct client write
  (`db.session.set`, outside any action) does to it.

The Go method `Redis.Multi` (`runtime.go:560`) and the client-side step list both go away;
clients gain "call drain after commit".

### 3.3 Syntax

Review risk 3: `set Session { … }` inline reads as part of the transaction. **Decided
2026-12-11 (13):** the syntax says what happens.

```
action signIn(customerId: Int, token: Text): Customer {
  let customer = one(Customer where Customer.id == customerId)
  if (customer == null) {
    raise "no such customer"
  }
  after commit {
    set SessionCache { token: token, customerId: customer.id }
  }
  return customer
}
```

Values inside `after commit` are evaluated in the transaction; the write happens after it.
Only `set` and `delete` of redis models are allowed in the block, and they are refused
outside one. This is a breaking change to every action that writes redis. The alternative,
keeping today's syntax and relying on documentation, was not taken.

### 3.4 Reading Redis in an action

Refused today (`specs/schema-language.md:495-496`). PostgreSQL cannot call Redis, so the
only exact form is a staged action: redis reads first (one `FCALL`), their results passed
as parameters into the PostgreSQL function, queued writes last. The compiler would refuse a
redis read that follows a PostgreSQL statement. This enables cache-aside reads. It is
additive and can wait; flagged so the plan structure leaves room for stages.

### Decisions needed (3)

11. **Decided 2026-12-11: the outbox**, for every cross-engine write.
12. Who drains: client after commit plus the `udb outbox drain` sweeper (recommended), or a
    worker only?
13. **Decided 2026-12-11: `after commit { … }`** (breaking).
14. Staged redis reads in actions: now, later, or never?
42. **Decided 2026-12-11: a per-row version in Redis that rejects older writes, built from
    the start**, to close the outbox ordering gap (3.2).

## 4. The seam between the language and an engine

### 4.1 What is there

No type represents a provider. String comparisons, by file:

| File | Sites | Decides |
| --- | --- | --- |
| `crates/udb-schema/src/caps.rs:85-93` | 2 | capability table; anything not `redis` is PostgreSQL |
| `crates/udb-schema/src/parse.rs:1685` | 1 | default versions |
| `crates/udb-schema/src/logic.rs:396, 431, 1642, 1826, 2191` | 5 | which datasource hosts an action, which models are queued |
| `crates/udb-schema/src/generate.rs:373, 460` | 2 | key-value client or SQL client |
| `crates/udb/src/logic.rs:88` | 1 | queue or execute a write |
| `crates/udb/src/lib.rs:814, 828, 859` | 3 | which datasources push and diff touch |
| `crates/udb/src/main.rs:413, 844` | 2 | command routing |
| `crates/udb/src/studio.rs:805, 896` | 2 | browser kind |
| `crates/udb/src/go.rs`, `stats.rs` | rest | generator and stats branches |

### 4.2 Step 1: a `Provider` enum

Parse `provider "…"` once into `enum Provider { Postgresql, Redis }` on `Datasource`. Every
site above becomes a `match` with no wildcard arm. No behaviour changes. Adding a variant
then fails compilation at each place that must decide, instead of silently inheriting
PostgreSQL's behaviour through `_ => POSTGRESQL`.

This is cheap, and it is all the seam needed for the work in sections 1 to 3. **Decided
2026-12-11 (15): the enum now.**

**Decided 2026-12-11 (43): no silent fallback to PostgreSQL, anywhere.**

- An unknown provider is an error at parse time, at the `provider` value, listing the
  supported engines. The parser already refuses one (`parse.rs:1639-1646`: ``provider `x`:
  use "postgresql" or "redis"``); with the enum that list is produced from the variants, so
  it cannot fall behind them.
- What goes is the fallback behind the parser: `caps::of` returns PostgreSQL's table for
  any string that is not `redis` (`caps.rs:88-93`), and several of the sites in 4.1 are an
  `if redis … else` whose `else` means PostgreSQL without saying so. Each becomes a `match`
  with one arm per engine and no wildcard.
- Anything an engine does not support is refused by name: the construct, the datasource and
  its engine, at the schema position. Never approximated, and never quietly handled the way
  PostgreSQL would. This is the `AGENTS.md` rule, applied to commands and servers as well
  as schema constructs: a PostgreSQL-only command refuses a redis datasource by name, and a
  Redis server without `FUNCTION` is refused by name at push.
- The rule is about which engine's behaviour applies. It does not touch the two fallbacks
  inside PostgreSQL in section 10, a read falling back from a standby to the primary (31)
  and apply falling back to verify (35); both are stated and reported, not silent.

### 4.3 Step 2: `Dialect` and `Backend` traits, extracted from two real implementations

**Decided 2026-12-11 (15): after Redis works**, not before.

Two layers, because `udb-schema` must stay free of I/O (the LSP and generators use it):

```rust
// crates/udb-schema: pure. What the language may ask of an engine and how a plan renders.
pub trait Dialect {
    fn provider(&self) -> Provider;
    fn caps(&self) -> Caps;
    fn default_versions(&self) -> (u32, &'static str);
    fn check_model(&self, schema: &Schema, model: &Model) -> Result<()>;   // beyond caps
    fn access_path(&self, model: &Model, query: &plan::Query) -> Result<plan::Access>;
    fn render(&self, schema: &Schema, routine: &plan::Routine) -> Result<Emitted>;
}

// crates/udb: I/O. What the commands need from a live server.
pub trait Backend {
    fn connect(url: &str) -> Result<Self> where Self: Sized;
    fn check_version(&mut self, source: &Datasource) -> Result<()>;
    fn recorded(&mut self) -> Result<Recorded>;            // catalogue, or udb:meta
    fn plan_push(&mut self, want: &Schema, opts: &PushOptions) -> Result<Vec<Step>>;
    fn apply(&mut self, steps: &[Step]) -> Result<()>;
    fn explain(&mut self, emitted: &Emitted) -> Result<Vec<Plan>>;
    fn stats(&mut self) -> Result<Stats>;
}
```

Layout: `crates/udb-schema/src/engine/{postgres,redis}.rs` and
`crates/udb/src/engine/{postgres,redis}/`. The existing `access.rs`, `diff.rs`,
`introspect.rs`, `logic.rs`, `migrate.rs` move under `engine/postgres/`; `redis.rs` under
`engine/redis/`. A third engine is then one directory in each crate, one enum variant and
one registry arm, and the compiler lists anything missed.

Rule to keep this honest: **a method enters a trait only when both engines implement it.**
The signatures above are a sketch of what PostgreSQL and Redis share after sections 1 to 3;
the real set comes from doing the extraction, not from imagining a third engine. Things only
PostgreSQL has (partitions, tenants, shards, migration files, row security) stay as
PostgreSQL commands that refuse another provider by name, as they do now.

Tradeoff: step 2 moves about 5,000 lines of PostgreSQL code without changing behaviour. It
is best done after Redis push and the plan exist, when the common shape is visible, and as
its own change with no feature work mixed in.

### 4.4 The lowered plan

```
.udb text -> Schema + routine AST (today) -> plan (new) -> Dialect::render -> SQL / Lua
                                               |
                                               +-> udb explain, LSP hover, loop classes
```

Plan nodes are few and engine-neutral: `Get`, `Scan { access, residual }`, `Aggregate`,
`Put`, `Patch`, `Remove`, `Loop { source, body, class }`, `Enqueue`, `Raise`, `If`, `Let`,
`Return`. `access` is `Key`, `Unique`, `IndexRange`, or `Table` (PostgreSQL only; the server
picks). The plan lives in `udb-schema` and is not embedded in clients, so it is not a wire
format and can change freely.

### 4.5 What this does not settle

Review risk 1 (the language is PostgreSQL semantics under other names) is wider than this
proposal. This work narrows it in three places: integer and null semantics get an
engine-neutral statement (1.6), `Caps` stops defaulting to PostgreSQL, and the plan gives
each construct an engine-neutral meaning before any text is emitted. Marking PostgreSQL-only
attributes as such in the syntax (`@@pg.partition(…)` or an engine block) is a separate
decision and is not made here.

### Decisions needed (4)

15. **Decided 2026-12-11:** the `Provider` enum now; the `Dialect` and `Backend` traits
    after Redis works.
16. **Decided 2026-12-11: yes, now.** A `version` on the embedded schema model, in the same
    change as the enum (review risk 5).
43. **Decided 2026-12-11: no silent fallback to PostgreSQL anywhere.** An unknown provider
    is an error at parse time listing the supported engines, and anything an engine does
    not support is refused by name (4.2).

## 5. Loops

### 5.1 What a loop costs today

```
// examples/store/logic.udb:34-40
for (item in OrderItem where OrderItem.orderId == orderId) {
  let product = one(Product where id == item.productId)
  if (product.stock < item.qty) {
    raise "not enough stock"
  }
  update Product set { stock: stock - item.qty } where id == item.productId
}
```

`crates/udb/src/logic.rs:471-490` emits `FOR item IN SELECT … LOOP … END LOOP`. For N items
that is 1 + 2N statements. No client round trips, since it all runs inside one function,
but each statement is planned and executed on its own. The same body written by hand would
be two statements whatever N is.

Client-side loops have the same problem with round trips instead: `createMany` is one
`INSERT` per record (`orm.ts:1263`), and an action that queues many redis writes appends to
a JSON array one element at a time, which copies the array each time
(`logic.rs:561-566`; "an action that queues very many is slow",
`specs/schema-language.md:519-520`).

### 5.2 Why the compiler cannot simply rewrite every loop

The loop above has sequential meaning. If two items of one order name the same product,
iteration 2 sees the stock iteration 1 left. The obvious set-based rewrite
(`UPDATE product SET stock = stock - i.qty FROM order_item i WHERE …`) updates that product
**once**, with one arbitrary item's quantity, and the stock check reads the original value
for both. It is faster and wrong.

So a rewrite is valid only when iterations are independent: no iteration reads or rewrites
what another wrote. The compiler can prove that in useful cases, for example when the
written key is unique per iteration because the source has a unique index covering it
(`@@unique([orderId, productId])` with `orderId` fixed by the filter).

Correction, 2026-12-11: `examples/store` already has that. `OrderItem`'s key is
`@@id([orderId, productId])` (`examples/store/models.udb:110`), so two items of one order
cannot name the same product, and the store's `payOrder` loop is provably independent as it
stands. The duplicate case above, and the error shown in 5.3, describe a model without such
a key; they are the general hazard, not a defect of the example.

### 5.3 Proposal

**a. Cost classes.** Every loop in the plan gets one, shown by `udb explain` and the LSP:

| Class | Meaning | Statements for N rows |
| --- | --- | --- |
| `set` | rendered as set-based statements | constant |
| `rows` | row by row inside the server | proportional to N, no round trips |
| `round-trips` | one client round trip per item | never emitted; refused |

**b. `batch NAME { … }`: a block whose loops must be set-based.** **Decided 2026-12-11
(17, 45).** The keyword is `batch`, and a batch names its datasource as a block:
`batch main { … }`. Two earlier drafts of this document wrote it as a loop form, first
`for all (…)` and then `batch for (…)`; both are replaced by the block.

```
procedure payOrder(orderId: Int) {
  // … checks on the order …
  batch store {
    for (item in OrderItem where OrderItem.orderId == orderId) {
      let product = one(Product where Product.id == item.productId)
      if (product.stock < item.qty) {
        raise "not enough stock"
      }
      update Product set { stock: stock - item.qty } where Product.id == item.productId
    }
  }
  update Order set { status: "paid" } where Order.id == orderId
}
```

What the block means:

- **It names one datasource.** `batch` with no name is a compile error; so is a name that
  is not a datasource of the schema.
- **It may hold any statements**: loops, queries, writes, `let`, `if`, `raise`. It is not
  only a wrapper for one loop.
- **Everything inside belongs to that datasource.** Every model, query and write in the
  block must be on the named datasource. The rule and its error are below.
- **Every loop inside must be set-based.** A `for` in the block declares that order does
  not matter and its iterations are independent. The compiler either proves it and emits
  class `set`, or refuses at the loop with the reason. Statements outside a loop are one
  statement each already and render as they do today.

A loop that cannot be made set-based:

```
logic.udb:34:5: this `for` is inside `batch store` and cannot be made set-based: two rows
  of `OrderItem` may name the same `Product` (item.productId is not unique for a given
  orderId).
  Add `@@unique([orderId, productId])` to OrderItem, or move the loop out of the `batch`
  block to run it row by row.
```

With a unique index or key over `(orderId, productId)` present, as `examples/store` has, it
emits:

```sql
-- logic.udb:36  the check, once
IF EXISTS (SELECT 1 FROM order_item i JOIN product p ON p.id = i.product_id
           WHERE i.order_id = $1 AND p.stock < i.qty) THEN
  RAISE EXCEPTION USING MESSAGE = 'not enough stock';
END IF;
-- logic.udb:39  the write, once
UPDATE product p SET stock = p.stock - i.qty
  FROM order_item i WHERE i.order_id = $1 AND p.id = i.product_id;
```

Two statements for any N. Rewrite rules for a loop inside a `batch`, each with its
independence condition:

| Loop body statement | Becomes |
| --- | --- |
| `insert M { … row … }` | `INSERT … SELECT` |
| `update M set { … } where M.key == row.f` | `UPDATE … FROM` (needs `row.f` unique per iteration) |
| `delete M where M.key == row.f` | `DELETE … USING` |
| `let x = one(P where P.key == row.f)` | a join |
| `if (cond) { raise … }` | one `IF EXISTS (… WHERE cond)` before the writes (needs no write to feed the condition) |
| `after commit { … }` | **refused** anywhere in a `batch`, by the datasource rule below. The first draft rewrote it to `INSERT INTO udb.outbox SELECT …`; that row no longer applies. |

Anything else in a loop inside a `batch` is refused, by name.

**The datasource rule. Decided 2026-12-11 (45).** A batch must name its datasource, and
every model, query and write inside the block must belong to it. A reference to a model of
any other datasource is a compile error at that reference, naming both datasources. That
covers a redis model inside `batch store`, and it covers `after commit`, whose only purpose
is a redis write.

No datasource named:

```
procedure payOrder(orderId: Int) {
  batch {
    …
```

```
logic.udb:33:3: `batch` needs a datasource: write `batch store { … }`.
  This schema has `store` (postgresql) and `cache` (redis).
```

A name that is not a datasource gets the same list: ``logic.udb:33:9: `stor` is not a
datasource; this schema has `store` (postgresql) and `cache` (redis)``.

A model of another datasource:

```
action payOrder(orderId: Int) {
  batch store {
    for (item in OrderItem where OrderItem.orderId == orderId) {
      update Product set { stock: stock - item.qty } where Product.id == item.productId
      after commit {
        delete ProductCache where ProductCache.id == item.productId
      }
    }
  }
}
```

```
logic.udb:38:16: `ProductCache` is on datasource `cache` (redis); this block is
  `batch store` (postgresql).
  Every model in a `batch` block must belong to the datasource it names.
  Move the redis write out of the block.
```

- The rule is checked before the independence proof, so the error is about the datasource
  and not about a rewrite that failed.
- It is checked against the **name on the block**, never inferred from what the block
  contains. That settles the list case: in `batch main { for (id in productIds) { … } }`
  the loop's source is a list and belongs to no datasource, and the body is checked against
  `main` all the same (d, below).
- It holds whatever the engine: `batch cache { … }` may not name a PostgreSQL model.
- Outside a `batch`, nothing changes. A plain `for` is not affected, and `after commit`
  inside a plain `for` queues one outbox row per iteration, as it does outside a loop.
- What it costs: a routine that must also refresh a cache does the PostgreSQL work in the
  `batch` and the redis writes after the block, in a plain `for` or one whole-set write.

Read into the decision here, not Nayan's words, and to confirm:

- The decision's example was written `for id in productIds { … }`, without parentheses.
  This document keeps today's `for (id in productIds)` and does not read the example as a
  change to the loop syntax.
- A `batch` inside a `batch` is refused, whichever names they carry.
- A range loop (`for (i in a..b)`) in a `batch` follows the same rule as any loop: set-based
  or refused.
- A block that holds no loop is accepted. It then guarantees only the datasource rule.
- `batch cache { … }` on a redis datasource: the datasource rule is defined above. What
  "set-based" means there is not: a redis loop is already one function call (5.4). It waits
  for redis routines (section 8, step 9) and is refused by name until then.

**c. Plain `for` keeps its meaning.** Sequential, always accepted. **Open (18):** whether
the compiler may fuse a plain `for` outside any `batch` into set-based statements when the
same proof succeeds. Recommendation: **no fusion at first.** A plain `for` is emitted
exactly as written, always class `rows`, so the emitted code is predictable and the only
way to get class `set` is to ask for it with a `batch` block. Fusion can be added later
without changing any routine's meaning; `udb explain` can meanwhile say "this loop would
pass inside a `batch`". An earlier draft recommended fusing silently.

**d. Loops over lists.** Today a loop runs over rows or an `Int` range
(`specs/schema-language.md:432`), and routine parameters have no list types. Add list
parameters and `for (x in list)`:

```
action restockMany(productIds: Int[], amount: Int) {
  batch store {
    for (id in productIds) {
      update Product set { stock: stock + amount } where Product.id == id
    }
  }
}
```

PostgreSQL: `UPDATE … WHERE id = ANY($1)`, one statement. This is what lets a client replace
a loop of N action calls (N round trips) with one call. A list belongs to no datasource;
the body is checked against the name on the block, here `store` (decision 45).

**e. Client bulk calls follow the same rule.** `createMany` becomes one multi-row `INSERT`;
`upsert` becomes `INSERT … ON CONFLICT` instead of read-then-write (review item 5). Same
cost classes, same trace.

### 5.4 Loops on Redis

A loop in a redis routine is a Lua loop inside one function: N commands, **one round
trip**, atomic. That is already the efficient form for Redis; there is no set-based
statement to rewrite to. The risk is the opposite one: a long script blocks every other
client of the server.

- A loop over a redis query must be bounded: by key, by a list parameter, or with a `limit`.
  An unbounded loop over an index is refused, or must be written as chunked.
- Chunked form: `for (s in Session where Session.tier == "trial" chunk 500) { … }` compiles
  to a function that handles 500 rows and returns a cursor; the caller repeats. It is
  explicitly **not atomic** across chunks and `udb explain` says so.
- Client bulk calls (`setMany`, `getMany`, `deleteMany`) are one `FCALL` with many keys.
- Outbox drain applies pending writes in batches, many per round trip.

### 5.5 Tradeoffs

- `batch` is a new keyword and a new block statement to teach, in the parser and
  in every editor surface (the list is in section 8, step 5). The alternative, an
  optimiser with no syntax, makes speed depend on whether a proof happened to succeed, with
  no way to ask for it. The request was to be able to rely on efficient loops, which needs a
  form that fails loudly.
- The independence analysis is real compiler work and must be conservative. A wrong "yes"
  corrupts data silently, so each rule needs a test that runs both forms against the same
  data and compares, including the duplicate-key case in 5.2.
- Aggregating duplicates (`group by productId` in a loop source) would let the stock example
  work without the unique index. It is a larger language addition and is not proposed here.

### Decisions needed (5)

17. **Decided 2026-12-11: yes, and the keyword is `batch`** (not `for all`). Its form was
    refined the same day to a block that names its datasource, `batch main { … }` (see 45),
    replacing `batch for (…)`. Nayan: "batch
    keyword is also good to have, so you can even update our current language, for Zed and
    VS Code, language server, schema, everything." Where it must land: section 8, step 5.
18. **Open.** Should plain `for` be fused automatically when provable, or left exactly as
    written so the emitted code is predictable? Recommendation: no fusion at first.
45. **Decided 2026-12-11, refined the same day: a batch names its datasource.** The form is
    a block, `batch main { … }`. `batch` with no datasource name is a compile error. The
    block may hold any statements (loops, queries, writes), not only loops. Every model,
    query and write inside must belong to the named datasource; a model of any other
    datasource, `after commit` included, is a compile error at that position naming both
    datasources. A loop over a list is checked against the named datasource too:
    `batch main { for (id in productIds) { … } }` is checked against `main` (5.3). The
    first form of this decision tied the rule to the datasource of a `batch for` loop's
    source; the block replaces it.
19. List parameters and `for (x in list)`: in this round?
20. Redis: refuse unbounded loops, with `chunk n` as the explicit non-atomic form?

## 6. Tracing efficiency

### 6.1 At compile time: `udb explain`

New command, no server needed for the default output. `udb advise`
(`crates/udb/src/advise.rs`) stays what it is: fixed rules about the schema. `explain` is
about one routine's emitted code.

```
$ udb explain payOrder
procedure payOrder(orderId: Int)        datasource store (postgresql)
  called as: SELECT pay_order($1)        1 round trip, 1 transaction
  statements: 4 fixed                    loops: 1 set (in batch store)

  logic.udb:27  let order = one(Order where …)
    SELECT … FROM "order" WHERE id = $1
  logic.udb:33  batch store                                           datasource store (postgresql)
    logic.udb:34  for (item in OrderItem …)                           class: set
      logic.udb:36  IF EXISTS (SELECT 1 FROM order_item i JOIN product p … )
      logic.udb:39  UPDATE product p SET stock = p.stock - i.qty FROM order_item i …
  logic.udb:42  update Order set { status: "paid" } …
    UPDATE "order" SET status = 'paid' WHERE id = $1
```

For an action it also shows the cross-engine part: outbox rows written per call, the redis
function each one becomes, and "drain: 1 round trip per batch". For a redis routine it
shows the commands inside the function with the access path chosen and each command's
complexity from a fixed table, since Redis has no planner to ask (example in 1.5).

Flags:

- `--plan`: connect and attach PostgreSQL's plan to each statement using
  `EXPLAIN (GENERIC_PLAN, FORMAT JSON)`. It needs no parameter values and executes nothing.
  It exists from PostgreSQL 16; the project already requires 17. A sequential scan on a
  table above a row threshold is flagged with the index that would remove it.
- `--json`: the same content for tools, CI and the Studio.
- `--deny rows` (and `--deny seq-scan`): exit 1 if any loop is class `rows`, so CI can hold
  the line once a codebase is clean. **Open (23):** whether it exists from day one.
  Recommendation: yes.
- No routine name: a summary table of every routine, action and trigger.

In the editor, the same data as hover text on a routine name, on a `batch` and on a
`for` (`crates/udb-schema/src/lsp.rs` already serves hover): `set-based · 2 statements` or
`row by row · 2 statements per OrderItem`.

### 6.2 Mapping the server back to the source

Each emitted statement carries a comment tag: `/* udb:payOrder logic.udb:39 */`. A file
name and line only; never a value or a URL. Then anything PostgreSQL already reports is
attributable to a `.udb` line: slow query logs, `auto_explain`, `pg_stat_statements`. Lua
functions get the same comments, and their names (`udb_cache.signOutEverywhere`) appear in
`SLOWLOG` and `FUNCTION STATS`.

### 6.3 At run time

- **Client hook.** `createClient(adapter, { trace: (event) => … })`, and the Go equivalent.
  One event per round trip: engine, routine or model operation, statement text or function
  name, duration, rows, and for an action the outbox rows queued and drained. Parameter
  values are left out unless asked for, because they are user data. This also closes review
  item 14.
- **`udb stats --routines`.** Per routine: calls, total and self time from
  `pg_stat_user_functions` (built in; needs `track_functions = pl`), and per tagged
  statement from `pg_stat_statements` when that extension is installed. For redis:
  `FUNCTION STATS`, `SLOWLOG`, and outbox depth and oldest pending age.
- **Redis per-call counters.** A function called with a trace flag returns, next to its
  result, the commands it ran, rows examined, residual-filter rejects and dead index
  entries repaired (1.4). Cheap to count in Lua and the only way to see inside a function.
- **`udb explain --analyze routine(args)`.** Runs the call in a transaction that is rolled
  back and reports real timings. Honest limit: per-statement plans inside a function need
  `auto_explain` loaded in the session, which needs elevated rights on many servers.
  Without it, `--analyze` reports function-level time and row counts only, and says so.

### 6.4 Tradeoffs

- Statement tags add a few bytes per statement and tie emitted text to file paths, so moving
  a routine between files changes the function body and shows as a diff on the next push.
  A routine name plus statement index would be stable, and less readable.
- `--plan` shows generic plans. The plan for a particular value can differ. That is the
  right default for a compile-time view and it is labelled as generic.
- Redis complexity figures are static bounds, not measurements; the per-call counters are
  the measurement.

### Decisions needed (6)

21. `udb explain` as a new command, or folded into `udb advise`?
22. Statement tags with file and line, or routine name and index?
23. **Open.** Should `--deny rows` exist from day one, or after the examples are clean?
    Recommendation: yes, from day one.

## 7. Not proposed

- A third engine, a Rust or Java client, `udb pull`. The review orders these after this.
- Redis Cluster, Sentinel-aware clients, connection pooling.
- For PostgreSQL replication (section 10): creating a physical standby (no SQL does it; udb
  verifies), restarting a server, failover and promotion, several primaries, routing reads
  to a logical subscriber, routed reads on a Citus cluster, changing a provider's parameter
  group through its API, and replicas of a redis datasource.
- Streams, lists, sets, pub/sub, counters as first-class model kinds. A `RateLimit` row
  with `HINCRBY` covers the counter case that exists in the examples.
- `@@check` and access rules on redis. Both wait on the raw-SQL question (review risk 1).
- Two-phase commit, sagas, compensating writes.
- `group by` in loop sources.
- An efficiency budget annotation on routines. `--deny` covers the need without syntax.

## 8. All decisions, and a suggested order

Status as of Nayan's walkthrough on 2026-12-11. **Decided** rows state the decision.
**Open** rows were discussed and left open on purpose, with the recommendation noted. Rows
with no status were not settled in the walkthrough and still show the recommendation.

| # | Decision | Recommendation, or what was decided | Status |
| --- | --- | --- | --- |
| 1 | Redis logic as server functions vs embedded plans | Server functions (Redis Functions); no cluster for now | **Decided** |
| 2 | TTL with indexes | Check on read and repair | |
| 3 | Residual filters on redis | Allow, report in `explain` | |
| 4 | Require `Model.field` when ambiguous, both engines | Yes (breaking) | **Decided** |
| 5 | Redis triggers | Deferred | **Decided** |
| 6 | Redis relations | After indexes and unique | **Decided** |
| 7 | `Timestamp` encoding | Microseconds | **Decided** |
| 8 | `Bytes` encoding | Hex | **Decided** |
| 9 | Redis push is recorded, resumable steps; amend `AGENTS.md` | Yes. The amendment is written with the change that implements the push | **Decided** |
| 10 | Does any live Redis data exist in the old format? | Offline re-encode only, unless it does; then a dual-read window | **Open** |
| 11 | Outbox table for cross-engine writes | Yes | **Decided** |
| 12 | Drain by client after commit plus CLI sweeper | Yes | |
| 13 | `after commit { … }` syntax | Yes (breaking) | **Decided** |
| 14 | Staged redis reads in actions | Later | |
| 15 | `Provider` enum now; `Dialect` and `Backend` traits after Redis works | Yes | **Decided** |
| 16 | Version the embedded schema model now | Yes | **Decided** |
| 17 | An explicit must-be-set-based form | Yes, keyword `batch` (not `for all`); a block, see 45 | **Decided** |
| 18 | Fuse plain `for` automatically when provable | No fusion at first; emit plain `for` as written | **Open** |
| 19 | List parameters and list loops | Yes | |
| 20 | Bound redis loops; `chunk n` | Yes | |
| 21 | `udb explain` as its own command | Yes | |
| 22 | Statement tag form | File and line | |
| 23 | `--deny rows` from day one | Yes | **Open** |
| 42 | Per-row version in Redis that rejects older writes, closing the outbox ordering gap (3.2) | Built with the outbox from the start, not later | **Decided** |
| 43 | No silent fallback to PostgreSQL anywhere (4.2) | An unknown provider is a parse-time error listing the supported engines; anything an engine does not support is refused by name | **Decided** |
| 44 | Where Redis will run in production (1.1) | Not known. Decision 1 needs Redis 7.0 or Valkey with `FUNCTION`, one server | **Open** |
| 45 | A batch names its datasource (5.3) | `batch main { … }`. No name is a compile error. Any statements inside; every model, query and write must belong to the named datasource, and anything else, `after commit` included, is a compile error naming both datasources. A list loop is checked against the named datasource | **Decided** (refined) |
| 24 | *(revised)* A `cluster` block in the datasource with named standbys, replacing `replicas env("NAME")` | Yes | |
| 25 | *(revised)* "Cluster mode" read as PostgreSQL's own replication | Confirm; Citus stays under 30 |
| 26 | Read-your-writes | Exact, by LSN check, within one client; skipped when the schema's `synchronous` line already guarantees it |
| 27 | Default `lag` bound | `5s` |
| 28 | Read-only transactions; identity row read from a standby | Yes; identity read stays on the primary |
| 29 | Read-only functions routed automatically | Yes, by proof; no annotation |
| 30 | `cluster` with `@@shard` | Settings and unrouted standbys allowed; routing and publications refused until tested on a multi-node cluster |
| 31 | No usable standby | Fall back to the primary |
| 32 | Push applies `system` (`ALTER SYSTEM`) and `database` (`ALTER DATABASE … SET`) | Yes; never restarts a server; reports what waits for one |
| 33 | Cluster steps outside the push transaction, recorded and idempotent; amend `AGENTS.md`; `migrate deploy` reads the schema for them | Yes, as decision 9 |
| 34 | A declared standby that is missing, slotless or over its `lag` refuses the push | Yes; `--no-cluster` is the explicit way round |
| 35 | udb creates replication, or only verifies it | **Both**, apply and verify, confirmed again in the walkthrough. Apply where the connected role may, verify otherwise, detected per capability (10.10). Physical standbys always verified | **Decided** |
| 36 | Who executes routing | The generated client; a proxy only behind `reader` |
| 37 | Cluster status | One reading: in the `udb stats` sample, in the Studio through `udb`, and `db.cluster.status()` in generated clients |
| 38 | `system` where the role may not `ALTER SYSTEM` | Verified. Not settled: `manage "verify"` as the explicit override; yes | **Decided** with 35, in part |
| 39 | Live parameters, slots, publications not in the schema | Report; remove only with `--prune` |
| 40 | `system` inside a `standby`, applied over its `url` | Later |
| 41 | Published models on the subscribing datasource | Read-only mirrors created by push |

Suggested order. Each step is shippable alone and each needs its invariant tests per
`AGENTS.md`; the server-backed ones run against throwaway PostgreSQL and Redis containers.

1. `Provider` enum; `version` in the embedded model; every `"redis"` / else site becomes a
   `match` with no wildcard, so no path falls back to PostgreSQL (decision 43). No behaviour
   change for a valid schema.
2. The lowered plan for the PostgreSQL routine compiler, with emitted SQL byte-identical to
   today's (a golden test over `examples/store`), and `udb explain` without `--plan`. This
   gives the tracing first, so every later step can be seen.
3. Redis format 2, `udb push` for redis (`udb:meta`, version check, library load,
   `--reencode`), `get`/`set`/`delete` through functions. The TypeScript runtime shrinks.
   The `AGENTS.md` sentence of decision 9 is written in this step. Open questions 10 and 44
   should be answered before it starts: the first decides whether `--reencode` is enough,
   the second whether the production server has `FUNCTION` at all.
4. Redis `@default`, `@unique`, `@@index`, composite keys, queries; the generated
   TypeScript surface; a Go redis client.
5. Loops: cost classes, the `batch NAME { … }` block with its datasource rule (45), list parameters,
   `createMany`/`upsert`. No fusion of plain `for` unless decision 18 says otherwise.

   **Every place `batch` must land.** Found by searching the repository at `705ae9c`
   for the `for` keyword and the statement tables around it; a new keyword that misses one of these parses in `udb` and shows
   as an error, or as plain text, in an editor.

   *Fix first, before any of it.* The editor files have already drifted, and adding a
   keyword on top would hide that:

   - `editors/zed/languages/udb/highlights.scm` is a copy of
     `editors/tree-sitter-udb/queries/highlights.scm` and lacks two things the original
     has: `"action"` in the declaration keyword list (line 3) and
     `(action_declaration name: (identifier) @function)` (line 53 of the original). An
     `action` is not highlighted as a declaration in Zed today.
   - `editors/zed/languages/udb/outline.scm` lists `function`, `procedure` and `trigger`
     declarations and no `action`, so an action is missing from Zed's outline. Same cause,
     same fix.
   - `editors/zed/extension.toml`, `[grammars.udb] rev`, is stale. The committed value is
     `bbb491c`; the working tree holds an uncommitted change to `62e6904`. Both are older
     than `b03095e`, the last commit that touched `editors/tree-sitter-udb/` and the one
     that added `action` to the grammar. Zed builds the grammar from that commit
     (`editors/README.md:94-95`), so an installed extension gets a grammar with no
     `action_declaration`. That is probably why the copy lacks the two lines: a query that
     names a node the pinned grammar does not have fails to load. Inferred, not tested.
   - Order: pin `rev` to a commit that holds the current grammar, bring the Zed copy back
     in line with the original, check that an `action` highlights in Zed. Only then add
     `batch`. The grammar change for `batch` must itself be committed before `rev` can
     point at it, so the pin moves a second time.

   *Rust: parser and AST* (`crates/udb-schema/src/logic.rs`)

   - `KEYWORDS` (`:243-246`), 19 entries today, gains `batch`; the reserved-name check
     (`:371`) then refuses a variable or parameter called `batch`. No `.udb` file in the
     repository uses that name. A schema outside it might, so this is a breaking change to
     state in the spec.
   - A new statement, `Stmt::Batch { datasource, body }`, beside `Stmt::For` (`:92`).
     `Stmt::For` and `Stmt::Range` do not change: a loop is a batch loop because of the
     block it sits in, not because of anything on the loop.
   - The statement parser (`:1196-1236` is the `"for"` arm) gains a `"batch"` arm: an
     identifier, then a block. `batch {` with no name is refused at `batch`, and the
     message lists the schema's datasources.
   - The checker's statement walks (`:2062`, `:2302`): resolve the name to a datasource
     (unknown name refused at the name, with the list); refuse a model of any other
     datasource at the reference, naming both (45); refuse `after commit` and a nested
     `batch`; mark every loop inside as must-be-set-based.
   - `crates/udb-schema/src/diagram.rs:267` walks loop bodies for writes and must walk a
     `batch` body too, or its writes vanish from the diagram.

   *Rust: compiler* (`crates/udb/src/logic.rs:471-490`, `:726`): loops inside a `batch`
   render set-based or are refused; the other statements render as they do now. After build
   step 2 this is the lowered plan: a `Batch { datasource, body }` node, and `Loop { class }`
   inside it.

   *Rust: language server and formatter*

   - Formatter keyword spacing, `crates/udb-schema/src/lsp.rs:159`, so `batch store {` keeps
     its spaces and its body indents one level.
   - Hover text for keywords, `crates/udb-schema/src/lsp/logic.rs:186-192`: an entry for
     `batch`. Hover on the name after it shows the datasource and its engine.
   - Completion: `batch` in `STATEMENTS` (`lsp/logic.rs:347-349`) and the snippet table
     (`:388-390`), and after `batch ` the schema's datasource names. Inside the block,
     model completion should offer only that datasource's models.
   - Navigation, `crates/udb-schema/src/lsp/navigate.rs`: the name after `batch` is a
     reference to the datasource, for go-to-definition, find-references and rename.
   - Loop variable scope, `lsp/logic.rs:124`, recognises `for` followed by `(`. A loop
     inside a `batch` block is one more brace deep and should already resolve; it needs a
     test, not a guess.
   - Diagnostics come from the checker, so the three errors of 5.3 (no name, unknown name,
     wrong datasource) need no code here, only tests that each lands on the right token.
   - `crates/udb-schema/src/lsp/tests.rs`: hover, completion, navigation and formatting of
     a `batch` block.

   *Tree-sitter grammar* (`editors/tree-sitter-udb/`)

   - `grammar.js`: a `batch_statement`, `seq("batch", field("datasource", $.identifier),
     field("body", $.block))`, added to `_statement` (`:126-139`). `for_statement`
     (`:155-164`) does not change. The name is required in the grammar, so `batch {` is an
     error node in the editor as well as an error from `udb`.
   - Regenerate `src/parser.c`, `src/grammar.json` and `src/node-types.json`.
   - Corpus tests, `test/corpus/routines.txt`: a `batch` block with a loop over a model, one
     with a loop over a list, one with statements and no loop, and `batch {` failing.
   - `test/highlight/schema.udb`: a `batch store { … }` block.
   - `queries/highlights.scm`: `"batch"` in the statement keyword list (line 8), and
     `(batch_statement datasource: (identifier) @type)`, the capture a datasource name
     already gets on a model (line 47).

   *Zed* (`editors/zed/`)

   - `languages/udb/highlights.scm`: the same two edits as the original, after the drift
     above is fixed.
   - `indents.scm` indents every `block`, so a `batch` body indents with no change.
     `brackets.scm` and `overrides.scm` need nothing. `outline.scm`: nothing for `batch`,
     which is a statement and not a declaration.
   - `extension.toml` `rev`, as above.
   - `grammars/udb.wasm` is rebuilt by `editors/zed/dev-install.sh`.

   *VS Code* (`editors/vscode/`). It has a TextMate grammar and no tree-sitter.

   - `syntaxes/udb.tmLanguage.json:394`, the statement keyword pattern
     (`let|if|else|for|in|…`), gains `batch`. A second pattern, `batch` followed by an
     identifier, scopes the name as a datasource name is scoped elsewhere in that file.
   - `language-configuration.json` needs nothing: braces already pair and indent.
     `CHANGELOG.md` gets a line, and the `.vsix` is repackaged.

   *Language spec and examples*

   - `specs/schema-language.md`: the Statements row (`:413`) gains `batch name { … }`; the
     refusals paragraph that ends "a keyword as a name" (`:423-430`) gains the three errors;
     the loop semantics after it (`:432-434`) say that a loop inside a `batch` is refused,
     not run row by row, when it cannot be made set-based. The actions table (`:466`) says
     `after commit` is not allowed inside a `batch`.
   - `examples/store/logic.udb:34`: the `payOrder` loop is 5.1's example and the natural
     first `batch store { … }`. No model change is needed: `OrderItem` already has
     `@@id([orderId, productId])` (5.2). The whole example rewritten is in
     `docs/design/store-example-before-after.md`.
   - `crates/udb-schema/src/plugins/crypto.udb:27` is a range loop outside any `batch` and
     stays as it is.

   *Checked, needs nothing:* `crates/udb-schema/src/generate.rs:92` is the list of
   TypeScript reserved words, and `batch` is not one; `studio/src/highlight.ts` colours
   TypeScript and Go only.
6. Outbox and `after commit`, with the per-row version (decision 42) in the same step. The
   outbox does not ship without it.
7. `explain --plan`, statement tags, `stats --routines`, the client trace hook.
8. PostgreSQL replication (section 10), in five parts. Parts a to c and e touch nothing in
   the Redis steps or the lowered plan and can move ahead of step 2 if the cluster is the
   more urgent need; only d has to wait.
   - a. **Status.** The cluster reading in `stats.rs`, in `udb stats`, and the Studio's
     Cluster panel, for whatever the server reports. Read-only, no syntax, no new privilege
     path. Smallest step and useful on its own.
   - b. **Declare and verify.** The `cluster` block in the parser and model; verification at
     push with `--no-cluster`; `udb cluster check`; drift in the status reading;
     `db.cluster.status()` in both generated clients. Needs a primary and a standby in
     throwaway containers.
   - c. **Apply on one server.** Mode detection (10.10), `manage`, then `database`, `system`
     and `synchronous`, physical slots, publications; the recorded steps of decision 33 and
     the `AGENTS.md` amendment; `--prune`. Tested with a superuser role and with one that is
     not, so both modes are exercised.
   - d. **Routing.** The `writes` fact on the plan, the `standbys` client option, the LSN
     rule and the synchronous shortcut, `route` in `explain` and `target` in the trace. After
     2 and 7, because it reads the plan and reports through the trace hook.
   - e. **Logical replication end to end.** Mirrors (decision 41), subscriptions applied and
     verified, cross-datasource push order, the ledger's redaction. Last: it is the only
     part that adds language beyond the datasource block, and it needs two servers under
     test.
9. Redis routines, then relations (decision 6). No redis triggers (decision 5).
10. The `Dialect` and `Backend` trait extraction (decision 15), as a move with no behaviour
    change.

Only after 10 does a third engine have somewhere to go.

## 9. Limits of this document

- Written from reading the code and specs cited above. Nothing here was prototyped, and no
  server was contacted.
- Claims about Redis Functions on specific managed services were not verified.
- Section 10 was not run against a standby, a subscriber or any managed host. Specifically
  unverified, and each should become a test or a checked reference before being relied on:
  - which parameters need a restart (10.3); push reads this from `pg_settings.context` and
    does not depend on the list written here;
  - the privilege functions and version numbers in 10.10's detection table
    (`has_parameter_privilege` and parameter grants in 15, `pg_create_subscription` in 16,
    `allow_alter_system` in 17);
  - whether `ALTER SYSTEM` is accepted on a server in recovery (10.3, decision 40);
  - the managed-host rows in 10.3 and 10.10 (RDS, Cloud SQL, Azure, Aurora, Patroni,
    CloudNativePG), which are from memory. The design does not depend on them: the mode is
    detected from the role, not from a host list;
  - the Citus setting named in 10.8, from memory;
  - the SQLSTATEs and standby behaviour in 10.4 and 10.5, which are PostgreSQL's documented
    ones.
- The mirror in 10.10 is the least designed part of section 10: what a mirrored model may
  take part in (relations, rules, routines) on the subscribing datasource is not worked out.
- The outbox ordering edge in 3.2 and the loop independence analysis in 5.2 are the two
  places where the design is least settled and where a wrong implementation loses or
  corrupts data. Both should start as failing tests. Decision 42 settles that the ordering
  edge is closed by a per-row version from the start; what the version is taken from and how
  a delete keeps it are not designed yet (3.2).
- The list of places `batch` must land (section 8, step 5) comes from searching for the
  `for` keyword and reading each hit. Nothing was built or loaded in an editor. The reason
  given there for the Zed highlights drift is an inference.
- Two questions are open because nobody has the answer yet, not because the design is
  undecided: whether live Redis data exists in the old format (10), and where Redis will
  run in production (44).

## 10. PostgreSQL replication and read replicas

Added 2026-12-11, after sections 0 to 9, and reworked the same day after a second call.
Numbered 10 so that no existing section or decision number moves; decisions 24 to 31 keep
their numbers and 32 to 41 are new.

Nayan's direction, first call: "we can definitely do that for the Postgres also, if we have
enabled for the Postgres the cluster mode or not. If we have not enabled the clustering, then
it's not needed."

Second call, which this revision follows:

> "Within Postgres we are able to do the configuration and settings with SQL; the same way
> we should be able to have that configuration option within our UDB schema, the application
> schema we create, so that we can write that functional logic like we do for models. I'm not
> talking about the client side, but when we are doing the migration."

> "We have the capability via UDB of querying Postgres for the current replicas and their
> status, so we should be able to get that information and list it in our Studio. If any
> clustering is set up, the udb client that is generated should be able to make those calls
> and feed the Studio, like we do for the metrics."

So the section now has three parts, in this order of importance:

1. **Declare** the cluster in the `.udb` file, in the datasource. `udb push` and migrations
   apply what the server lets them apply and verify the rest (10.2, 10.3, 10.10).
2. **Show** the cluster: one status reading, used by `udb stats`, the Studio and a typed call
   in the generated client (10.6).
3. **Route** reads. The policy is still compiled from the schema; the generated client
   executes it (10.4, 10.5).

It stays **opt-in per datasource**. A datasource without a `cluster` block compiles,
generates, pushes and runs exactly as today: same generated files, same statements, same
`udb explain` output.

The first version of this section had the client application list replica connections by
hand (`replicas env("…")`, a comma-separated list) and left every server setting to whoever
ran the servers. That is what the second call rejects, and it is replaced below.

### 10.1 What is there today

Nothing declares, applies, verifies or routes. One thing reads.

| Area | Today | Where |
| --- | --- | --- |
| Datasource settings | `provider`, `version`, `url`, `rules`, each a quoted string or `env("NAME")`. Any other key is refused: "a datasource takes provider, version, url and rules, not …". No nested block, no server setting, no replica. | `crates/udb-schema/src/parse.rs:1597-1679`, `crates/udb-schema/src/ir.rs:183-198`, `specs/schema-language.md:680-703` |
| Push | One transaction per datasource: plan, apply, one row in `public._udb_migrations` with the SQL and the schema text. The only server-level thing a push does is `CREATE EXTENSION IF NOT EXISTS`. It never sets a server or database parameter. | `crates/udb/src/main.rs:508-540`, `crates/udb/src/diff.rs:1-6,255-266`, `crates/udb/src/lib.rs:30`, `specs/postgres.md:43-46` |
| Migrations | A file and its history row are one transaction. `deploy` reads only the files, not the schema. | `crates/udb/src/migrate.rs:280-300` |
| Cluster status | `udb stats` reads `pg_stat_replication`: per standby its `application_name`, `state`, and bytes of WAL not yet replayed. Empty on a standby and for a role that may not read the view. Printed as `replica NAME STATE (lag N)`. | `crates/udb/src/stats.rs:48-50,65-70,137-151,366-369`, `specs/postgres.md:117-118` |
| Studio | The Monitor asks `udb` for the same sample over the bridge (`action: "stats"`), at most once per two seconds per datasource, and shows one "Replicas" tile: a count and a line per standby. Nothing about slots, sync mode or the schema. | `crates/udb/src/studio.rs:1384-1392,1396-1406`, `studio/server.ts:194-211`, `studio/src/Monitor.tsx:168-179`, `studio/src/types.ts:123` |
| Generated clients | No statistics or status call of any kind. The TypeScript `Adapter` is one connection (`postgres.ts:24-27`); the Go client runs on the `Querier` it is given (`runtime.go:21-37`). The runtime already separates `read` from `write` (`orm.ts:491-499`), both on the one connection. | `clients/typescript/runtime/`, `crates/udb/src/runtime.go` |
| Routine calls | A `function` is `SELECT name(…)` through `queryRaw`; a `procedure` is `CALL` through `executeRaw`. | `crates/udb-schema/src/generate.rs:146,155`, `crates/udb/src/go.rs:308,316` |
| Citus | `@@shard`: distributed and reference tables, key rules, `db.shard(value)`. Tested on one node. | `specs/schema-language.md:141-160`, `specs/postgres.md:264-297` |

Two corrections to how the second call described things, so the proposal starts from the
code:

- **The Studio's metrics do not come from a generated client.** They come from the `udb`
  binary: the Studio's server asks the Rust bridge, which runs `stats::postgres`
  (`studio.rs:1384-1392`). No generated client is involved and the browser never sees a
  connection. 10.6 keeps that path for the Studio and gives the generated client the *same
  reading* as its own typed call.
- **What `udb` can query today is three columns** (`stats.rs:140-144`): name, state, replay
  lag in bytes. Slots, sync state, lag in time, pending settings and the standby's own view
  are not read yet.

How Citus relates is unchanged: it splits **rows** over nodes; a replica is a **copy** of a
server. `@@shard` is not a cluster setting in this section's sense; 10.8 covers using both.

Also unchanged: nothing marks a routine as read-only. A `function` may contain `insert`,
`update` and `delete` (`crates/udb-schema/src/logic.rs:1320-1425`) and is created with the
default volatility (`crates/udb/src/logic.rs:846-848`). 10.4 derives the fact.

### 10.2 The `cluster` block

```
datasource main {
  provider "postgresql"
  version  "17"
  url      env("DATABASE_URL")

  cluster {
    // Server parameters: ALTER SYSTEM SET. Whole server, every database on it.
    system {
      wal_level             "replica"
      max_wal_senders       "10"
      max_replication_slots "10"
      wal_keep_size         "1GB"
    }

    // This database only: ALTER DATABASE … SET. Applies to new sessions.
    database {
      synchronous_commit "remote_apply"
    }

    // Becomes synchronous_standby_names. Every name must be a standby declared below.
    synchronous "any 1 (eu, us)"

    // A physical standby. Infrastructure makes it; push verifies it (10.3).
    standby eu {
      slot "eu"                       // physical slot on the primary; push creates it
      lag  "5s"                       // verified at push; also the routing bound (10.5)
      url  env("DATABASE_EU_URL")     // optional: with it, the client may read here
    }
    standby us {
      slot "us"
      lag  "5s"
      url  env("DATABASE_US_URL")
    }
    standby dr {                      // no url: verified and shown, never read from
      lag "5min"
    }

    // A managed reader endpoint that balances over servers udb cannot name.
    reader env("DATABASE_READER_URL")

    // Logical replication, publishing side. The subscribing side: 10.10.
    publication orders_feed {
      tables Order, OrderLine
    }
  }
}
```

What each line means, and what the checker refuses offline, at the key's position:

- **`cluster`** is valid only on a `postgresql` datasource. An empty block is refused.
- **`system { name "value" }`** and **`database { name "value" }`**. A name is a plain
  identifier and a value a quoted string; a name set twice is refused. The checker keeps no
  table of PostgreSQL parameters: whether a name exists, what values it takes and whether it
  needs a restart is asked of the server at push time (`pg_settings`, 10.3). That is one
  source of truth and follows new server versions for free. Refused offline:
  `synchronous_standby_names` (derived from `synchronous`), and `primary_conninfo` and any
  other parameter whose value is a connection string (`AGENTS.md`: URLs come from the
  environment).
- **`synchronous "…"`** takes PostgreSQL's own forms, `first N (a, b)` and `any N (a, b)`.
  Names not declared as a `standby` are refused, as is `N` above the number of names.
- **`standby NAME { … }`**. `NAME` is the standby's `application_name`, which is how the
  primary lists it in `pg_stat_replication` and how `synchronous_standby_names` refers to
  it. `slot` names a physical replication slot on the primary. `lag` is a duration. `url
  env("NAME")` is optional and has the same form and reason as the datasource's `url`.
- **`reader env("NAME")`** is for hosts where the read endpoint is a balancer and the
  servers behind it do not appear on the primary by name (10.3, managed hosts). It can be
  routed to and cannot be verified from the primary.
- **`publication NAME { tables A, B }`** names models of this datasource. A `MemoryOnly`
  model is refused (an `UNLOGGED` table is not published); a model without a primary key is
  refused, because `UPDATE` and `DELETE` on it would fail once published.
- **`subscription NAME { from SOURCE.PUBLICATION  connect env("NAME") }`** goes in the
  datasource that receives the rows, and names a publication declared in the same schema
  file. `connect` is the address the subscribing server uses to reach the publisher, from
  the environment like every URL. Example and rules: 10.10.
- **`manage "auto" | "verify"`** is optional; `auto` is the default. It is the one explicit
  override of the mode detection in 10.10.
- With a `@@shard` model in the datasource, `standby … url` and `reader` are refused in the
  first round (10.8).

The embedded schema model (`ir.rs:183-198`) carries the block without the variable names: a
standby is its name, slot, lag and `routed: true|false`, as `url_env` is skipped today
(`ir.rs:192-194`). So does every generated file.

This fixes the standby names and count in the schema, where the first version kept the count
in the environment. That is the point of the second call (the schema says what should
exist), and it costs something in development, where no standby exists: see `--no-cluster`
in 10.3 and decision 34.

### 10.3 What push applies and what it verifies

PostgreSQL configures replication partly in SQL and partly outside it. The split decides
what `udb push` does.

| Declared | Push does | SQL | In a transaction | Privilege | Takes effect |
| --- | --- | --- | --- | --- | --- |
| `system { … }` | **Applies** | `ALTER SYSTEM SET name = 'value'`, then `SELECT pg_reload_conf()` | **No**: PostgreSQL refuses it in a transaction block | Superuser, or (15+) `GRANT ALTER SYSTEM ON PARAMETER` | Per parameter: on reload, or only after a **server restart** |
| `synchronous` | **Applies** | `ALTER SYSTEM SET synchronous_standby_names` | No | As above | On reload |
| `database { … }` | **Applies** | `ALTER DATABASE name SET name = 'value'` | Yes | Database owner; superuser for superuser-only parameters | New sessions |
| `standby … slot` | **Applies** | `SELECT pg_create_physical_replication_slot('eu', true)` | Not undone by rollback | `REPLICATION` attribute or superuser | Immediately |
| `publication` | **Applies** | `CREATE PUBLICATION`, `ALTER PUBLICATION … ADD/DROP TABLE` | Yes | `CREATE` on the database; owner of each table | Immediately; needs `wal_level = logical` to carry changes |
| `subscription` (10.10) | **Applies** | `CREATE SUBSCRIPTION`, on the *other* server | No, when it creates its slot | Superuser, or (16+) `pg_create_subscription` | Starts a copy |
| `standby` itself | **Verifies**, always | Reads only | | `pg_monitor` to see other sessions' rows | |
| `reader` | Nothing at push | | | | |

**What is infrastructure.** A physical standby is a second server: a machine, a base backup
of the primary's data directory, a `standby.signal` file, a `primary_conninfo` holding a
password, and a process started by something that is not SQL. `pg_hba.conf` on the primary
must let it in. No statement creates any of that, so udb does not pretend to. The schema
declares that standby `eu` **should exist**, and push checks that it does.

**Verification.** Before anything is changed, for each declared standby, on the primary:

| Check | Read from | Refused with |
| --- | --- | --- |
| Connected | a row in `pg_stat_replication` with that `application_name` and `state = 'streaming'` | "standby `eu` is not connected" (or "is `catchup`") |
| Slot present and used | `pg_replication_slots`: the slot exists, is physical, `active`, and `wal_status` is not `lost` | "slot `eu` does not exist" / "is not in use" / "has lost its WAL; the standby must be rebuilt" |
| Lag within the limit | `replay_lag` in `pg_stat_replication`, against the standby's `lag` | "standby `eu` is 42s behind; the schema allows 5s" |
| Sync role | `sync_state` against the `synchronous` line | "standby `eu` is `async`; the schema makes it synchronous" |
| With `url`: it is that standby | on the standby: `pg_is_in_recovery()` is true, and `pg_stat_wal_receiver.slot_name` is the declared slot | "`DATABASE_EU_URL` is not a standby" / "streams through another slot" |

A mismatch **refuses the push before any statement runs**, with the message at the schema
position of the `standby`, as every other construct a backend cannot honor
(`AGENTS.md`). Three consequences to accept or not (decision 34):

- A standby that is down blocks every push, including a schema fix needed during the same
  incident. So there is an explicit way out: `udb push --no-cluster` skips this whole
  section's work (settings, slots, verification), says so on its first line, and records
  that in the ledger row. It is also what a development database uses.
- Lag is a reading at one instant. A push during a write burst can be refused and pass a
  minute later. Push reads it once and does not wait.
- The verifying role needs `pg_monitor`. Without it PostgreSQL returns the rows with NULL
  columns (`stats.rs:137-138` already notes this), and "cannot see" must be reported as
  that, never as "not connected".

`udb cluster check FILE` runs only the verification and exits non-zero on a mismatch, for
deploy pipelines and alerts.

**Applying, and the one-transaction rule.** `AGENTS.md` says a push runs in one transaction
per datasource, and `main.rs:515-537` does that. `ALTER SYSTEM` cannot run in a transaction
block and a created slot survives a rollback, so this part cannot be inside it. Proposed
order:

1. Verify (above). Nothing has changed yet.
2. **Cluster steps**, outside the transaction, each idempotent: read the live value, act only
   on a difference, then write its own ledger row. `ALTER SYSTEM` for each changed
   parameter, one `pg_reload_conf()`, slots created. A crash after a step and before its row
   leaves a step that the next push finds already done.
3. The **schema transaction**, as today, now also holding `ALTER DATABASE … SET` and the
   publication statements. Publications go after the tables they name are created.
4. Report: which parameters now wait for a restart (`pg_settings.pending_restart`).

This is the same amendment to `AGENTS.md` that decision 9 asks for Redis pushes (2.3):
"recorded, resumable steps" where one transaction is impossible. It is decision 33.

**Restarts.** `wal_level`, `max_wal_senders`, `max_replication_slots`, `hot_standby` and
`shared_preload_libraries` only change at a server start. **Push never restarts a server.**
It writes the value, prints `restart needed: wal_level (running "replica", set "logical")`,
and exits non-zero if a later step in the same push depends on the running value (a slot
when `max_replication_slots` is still 0). The steps are idempotent, so the same push is run
again after the restart. Until then the status view shows the parameter as pending (10.6).

**Per server, not per database.** `ALTER SYSTEM` writes `postgresql.auto.conf` on the one
server it runs on. Two things follow:

- It is not replicated. A parameter that matters on the standby (`hot_standby_feedback`,
  `max_standby_streaming_delay`) must be set there. Proposed: a `system { … }` block inside
  a `standby` that has a `url`, applied over that connection. Whether `ALTER SYSTEM` is
  accepted on a server in recovery was not tested here (section 9).
- Two schema files pushed to two databases of one server both own `system`. The second push
  sees the first one's value as drift. Not solved; reported.

`ALTER DATABASE … SET` is stored in the catalog, so standbys receive it.

**Removal.** A parameter, slot or publication that is live and not in the schema is reported
as drift and left alone. `--prune` (which push already has, `main.rs:1001`) resets the
parameter (`ALTER SYSTEM RESET`), drops the publication, and drops the slot only if it is
inactive. Dropping a slot forces its consumer to be rebuilt, so it is never implied.
Publications udb made are marked with a `udb:` comment, as managed roles are
(`crates/udb/src/access.rs:4-5`), and only those are ever changed. Slots cannot carry a
comment; only slots named in a schema, or pruned by name, are touched.

**Managed hosts.** Stated from memory and not verified (section 9):

| Host | `system` | Standbys | Seen in `pg_stat_replication` |
| --- | --- | --- | --- |
| Self-hosted, Patroni, CloudNativePG | Works, unless an operator owns the configuration and overwrites it. PostgreSQL 17 can switch `ALTER SYSTEM` off (`allow_alter_system`). | Made by the operator | Yes |
| Amazon RDS, Google Cloud SQL, Azure | **Refused by the host.** Parameters are set in a parameter group or flags, through the provider's API. No true superuser. | Made through the provider's API | Yes, to a monitoring role |
| Amazon Aurora | Refused | Readers share storage; they are not streaming standbys | **No**: use `reader` |

Every "Applies" in the table above is conditional. Where the connected role may not do it,
that item falls back to **verify**: push compares the declared value with the live one and
refuses with the list of what to change at the provider. The schema stays the statement of
what should be true; who makes it true differs. How the mode is detected, per capability,
is in 10.10.

**Migrations.** `migrate dev` renders the plan to a file that runs in one transaction with
its history row (`migrate.rs:280-285`). The transactional statements (`ALTER DATABASE … SET`,
publications) go in the file like any other change. The non-transactional ones cannot.
Proposed: `migrate deploy` takes the schema file as `push` does, verifies first, runs the
cluster steps from the schema's `cluster` block, then the pending files; each cluster step
is a history row of its own. `--no-cluster` applies here too.

### 10.4 Who routes a read

Said plainly, because the second call can be read otherwise: **nothing in PostgreSQL sends a
query to a standby.** A standby answers only what connects to it. Declaring a cluster in the
schema and pushing it makes the standbys exist and be checked; it does not move one read.
Something in front of the servers must choose a connection per call. There are two places
that can be:

- **The generated client** (proposed). It is the only component that knows, per call,
  whether a routine writes, and that holds the position of its own last write (10.5).
- **A proxy** (PgBouncer, PgCat, a provider's reader endpoint). A proxy sees SQL text or a
  port number. It cannot know that `SELECT open_orders($1)` is read-only and that
  `SELECT pay_order($1)` is not, and it knows nothing of the caller's last write. So a proxy
  can **balance** reads over several standbys behind one address, which is what `reader` is
  for, but the choice between "primary" and "a read address" is still made by the client.

So "not the client side" holds for the **configuration**: the application no longer lists or
describes replicas. It does not hold for **execution**. What the application writes shrinks
to handing over one connection per declared name:

```ts
const db = await createClient(nodePostgres(process.env.DATABASE_URL!), {
  standbys: {
    eu: nodePostgres(process.env.DATABASE_EU_URL!),
    us: nodePostgres(process.env.DATABASE_US_URL!),
  },
});
```

```go
db := store.New(primary, store.Standbys{Eu: eu, Us: us})   // each a *sql.DB
```

- The `standbys` option exists only when the datasource declares a `standby` with a `url` or
  a `reader`. Its keys are generated from the schema, so a missing or misspelled standby is
  a compile error. A plain datasource's `createClient` does not change.
- A name left out at run time is not routed to. Development passes none.
- On connect the client checks `pg_is_in_recovery()`: false on the primary, true on each
  standby. A miswired URL is refused before any call.
- Session setup done on the primary is repeated on each standby: the tenant `search_path`
  (`postgres.ts:322-330`) and the shard pin.
- `udb push`, `diff`, `migrate`, `partitions` and `outbox` always use `url`.

The policy itself is compiled from the schema, never taken from SQL text:

| Call | Goes to | Why |
| --- | --- | --- |
| Model reads outside a transaction: `findUnique`, `findMany`, `count`, aggregates, relation includes, `reach`, `search`, `nearest` | **standby** | Already the runtime's `read` path (`orm.ts:496-499`). All statements of one call run in one transaction on one standby, so an include sees one snapshot. |
| A `function` the compiler proves read-only | **standby** | Rule below. |
| A `function` that is not proven read-only | primary | It may write. |
| `procedure` | primary | `CALL`; exists to write. |
| `action` | primary | One transaction with its outbox rows (10.7). |
| Model writes: `create`, `update`, `delete`, `upsert`, `createMany` | primary | |
| Triggers | primary | They run inside the write that fires them. |
| Anything inside `transaction(…)` or `as(…)` | primary | The client cannot know what the callback will do. See the read-only form below. |
| `queryRaw`, `executeRaw` | primary | The client cannot see into SQL text. |
| A read of a `@@storage(MemoryOnly)` model, or a function that reads one | primary | An `UNLOGGED` table is not replicated (`specs/postgres.md:199-202`); a standby refuses to read it. |

**Read-only functions.** The routine walk in `crates/udb-schema/src/logic.rs:2217-2350`
already visits every `insert`, `update`, `delete`, `set` and call in a body; today it folds
reads and writes into one `models` set. It gains one derived fact, `writes: bool`. A function
is read-only when its body has no `insert`, `update`, `delete` or `set`, calls no procedure,
calls only functions that are themselves read-only, and names no `MemoryOnly` model. Nothing
in the checker forbids recursion, so "writes" is computed over the call graph
(`logic.rs:2213`) until it stops changing.

- The flag belongs on the lowered plan (4.4), where `udb explain` reads it. The generated
  client gets one boolean per function and a dedicated call path; today a function call goes
  through `queryRaw` (`generate.rs:146`), which must stay on the primary for user SQL.
- The proof is conservative. A function not provably read-only stays on the primary.
- Function volatility is left alone.
- Every standby call runs in a `READ ONLY` transaction, and a standby refuses writes anyway
  (SQLSTATE 25006). A wrong "read-only" fails loudly and can never write to the wrong place.

**Read-only transactions.** Applications that use access rules run every request inside
`as(…)` (`orm.ts:438-490`), which would keep all their reads on the primary. Proposed:
`db.read((tx) => …)` and `as(auth, work, { read: true })`. The callback's write methods,
procedures and actions are refused before any statement is sent; the transaction runs
`READ ONLY` on a standby. One caution: with `auth from Model`
(`specs/schema-language.md:204`) the role is read from a row, and on a standby that row can
be up to `lag` old, so a role just revoked still applies for that long. Decision 28.

### 10.5 Lag and read-your-writes

A standby is behind the primary by a small, varying amount.

**Your own writes.** `await db.order.create(…)`, then `await db.order.findMany(…)`: on a
lagging standby the new order is missing.

> **Default rule: a client never reads from a standby anything older than its own last
> committed write.**

Mechanism, by write-ahead log position (LSN):

1. A committed write on a client marks it "has written".
2. The next standby-eligible read first asks the primary for `pg_current_wal_lsn()`.
3. The chosen standby is asked for `pg_last_wal_replay_lsn()`. At or past the position: the
   read runs there and the mark is cleared for that standby. Behind: the read runs on the
   primary.

Cost: two extra round trips on the first read after a write, none otherwise.

| Option | Exact | Cost |
| --- | --- | --- |
| a. No guarantee | No | None. Users find it in production. |
| b. Primary for N ms after a write | No. Wrong whenever lag exceeds N. | None |
| **c. LSN check (recommended)** | Yes, within one client | Two round trips on the first read after a write |
| d. Synchronous replication with `remote_apply` | Yes, for everyone | Every commit waits for the standbys |

**The schema can now choose d.** With `database { synchronous_commit "remote_apply" }` and a
`synchronous` line that requires **every routed standby** (`first 2 (eu, us)` with two
routed standbys), a commit does not return until those standbys have applied it. The
compiler can see that from the block, and the generated client then skips the LSN check.
With `any 1 (eu, us)` only one of the two is guaranteed and the check stays. This is a
consequence of declaring the cluster in the schema that the first version could not have:
the client's rule follows the server's configuration, from one text.

The rule covers **one client object**. Across processes, `db.position()` returns an opaque
token after a write and `db.after(token)` returns a client that honours it.

**Other people's writes: bounded staleness.** A read with no write before it may return data
up to the standby's `lag` old. The client samples the primary's LSN once per second; a
standby is within `lag "5s"` if it has replayed the position sampled five seconds ago. A
standby that falls behind is skipped until it catches up. This is the same `lag` that push
verifies, so one number means one thing in both places.

A `reader` endpoint has no declared `lag` of its own; it takes the smallest `lag` of the
block, or `5s` when there is none. Each of its connections stays on one server, so both
checks work per connection.

**Failures.** When every standby is skipped or unreachable, reads go to the primary. A
standby read that fails with a connection error or a recovery conflict (SQLSTATE 40001,
class 57P) is retried once on the primary, which is safe because it is read-only.

**Isolation.** A standby read uses the `REPEATABLE READ` transaction the runtime opens today
(`postgres.ts:410`). `SERIALIZABLE` is not available on a standby and nothing uses it.

### 10.6 Cluster status: `udb stats`, the Studio, the generated client

One reading, three consumers. It extends what `stats.rs:137-151` already asks.

**What is read.** All of it read-only, all of it from the primary unless marked:

| Part | Source | Fields |
| --- | --- | --- |
| This server | `pg_is_in_recovery()`, `pg_current_wal_lsn()` | role (`primary` or `standby`), position |
| Each standby | `pg_stat_replication` | name, `state`, `sync_state`, lag in bytes (today's column), `write_lag` / `flush_lag` / `replay_lag` in seconds |
| Each slot | `pg_replication_slots` | name, kind (physical or logical), `active`, bytes of WAL it holds back, `wal_status` |
| Sync mode | `pg_settings` | `synchronous_commit`, `synchronous_standby_names` |
| Declared parameters | `pg_settings` | running value, `pending_restart`, `context` (restart, reload, session) |
| Publications | `pg_publication`, `pg_publication_tables` | name, tables |
| On a standby, when its `url` is set | `pg_stat_wal_receiver`, `pg_last_wal_replay_lsn()`, `pg_last_xact_replay_timestamp()` | receiver status, slot, replay position, age of the last replayed commit |

Never read or returned: `client_addr`, `conninfo`, any host name or URL (`AGENTS.md`).
Names and states are the server's text and are bounded and escaped before printing, as the
existing `replica` line is.

**Drift from the schema.** Each declared thing is compared with the reading, by the same
rules push verifies with (10.3), plus what verification cannot refuse:

```
$ udb stats schema.udb
…
cluster            primary at 0/5A3C1D8, synchronous any 1 (eu, us), commit remote_apply
standby eu         streaming, quorum, lag 1.2 kB / 0.04s, slot eu          ok
standby us         streaming, quorum, lag 8.9 MB / 6.10s, slot us          DRIFT: lag over 5s
standby dr         not connected                                           DRIFT: not connected
slot    old_etl    physical, inactive, holds 14 GB of WAL                  DRIFT: not in the schema
setting wal_level  running "replica", set "logical"                        restart needed
publication orders_feed   Order, OrderLine                                  ok
```

**One definition.** The status query and its comparison are rendered once, in Rust, as a
single read-only statement that returns one JSON document: the declared values enter as
quoted literals and are joined to the views above, so the server computes the drift. Every
consumer sends that statement and gets that document. There is no second copy of the
comparison in TypeScript or Go to disagree with the first (`AGENTS.md`: one model; database
work stays in Rust behind `udb`).

**`udb stats`.** `PgSample` (`stats.rs:27-55`) gains `cluster`, absent for a datasource
without the block. The existing `replicas` list stays, so `--json` readers do not break.
`udb cluster check` (10.3) is this reading with an exit code.

**Studio.** The Monitor already receives the sample (`studio.rs:1384-1392`,
`server.ts:194-211`), so the new field arrives with no new bridge action and shares the
two-second cache. The "Replicas" tile (`Monitor.tsx:168-179`) becomes a **Cluster** panel:

- a header: primary, position, sync mode;
- one row per standby: state, sync role, lag in bytes and seconds against its limit, slot,
  whether clients may read from it;
- slots, with the WAL each holds back (an abandoned slot fills the disk; today nothing in
  udb shows it);
- declared parameters with running value and "restart needed";
- publications;
- every drift line, marked.

A datasource without `cluster` keeps today's tile, which still lists whatever standbys the
server reports.

**Generated client.** A typed call, generated only when the datasource declares `cluster`:

```ts
const c = await db.cluster.status();
c.role;                    // "primary"
c.standbys[0];             // { name: "eu", state: "streaming", sync: "quorum",
                           //   lag_bytes: 1200, replay_lag_seconds: 0.04,
                           //   slot: "eu", within_lag: true, routed: true }
c.slots; c.settings; c.publications;
c.drift;                   // [{ what: "standby us", problem: "lag over 5s" }]
```

```go
c, err := db.Cluster(ctx)  // store.ClusterStatus, the same fields
```

- Same statement and same shape as `udb stats --json`'s `cluster`, generated from the one
  Rust definition. For an application's health endpoint, an alert, or its own dashboard.
- It runs on the primary connection as the application's role. Without `pg_monitor` that
  role sees its own sessions only, and the result says `visible: false` instead of reporting
  standbys as missing.
- The client adds what only it knows: for each standby it holds, whether it is currently
  being read from or skipped, and why (the `pinned` reasons of 10.9).

**On "feed the Studio".** Proposed: the Studio keeps reading through `udb`, as its metrics
do, and the generated client gets the same reading for the application's use. An
application pushing its readings *into* a Studio would need the Studio to accept data from
the network; today it is a local tool behind a launch secret, and its browser is kept away
from connections on purpose. If the intent was an application-hosted status page, the typed
call is what builds it. Decision 37.

### 10.7 With the outbox (section 3.2)

- An action runs on the primary, always: its PostgreSQL writes and its `udb.outbox` rows are
  one transaction.
- Drain runs on the primary, always: it takes an advisory lock and deletes rows.
  `udb outbox status` also reads the primary.
- After an action the client is marked "has written", so its next read obeys 10.5.
- Read-your-writes covers PostgreSQL only. With standbys there are two independent delays
  after an action (replay, outbox drain), and no ordering between them is promised.
- `udb.outbox` is never put in a publication.

### 10.8 With Citus

Sharding and replication are independent: each Citus node may have its own standbys.

- A client talks to the coordinator; a routed standby would be the coordinator's. Whether it
  then reads workers' primaries or standbys is Citus configuration
  (`citus.use_secondary_nodes`, from memory), which udb neither sets nor sees.
- The exact rule in 10.5 cannot hold there: the LSN check compares the coordinator and its
  standby and says nothing about each **worker's** standby, where the rows are.
- The repository's Citus evidence is one node (`specs/postgres.md:296-297`).

Proposal: with a `@@shard` model in the datasource, `cluster` may declare `system`,
`database` and unrouted standbys of the coordinator (verified and shown), and `standby …
url`, `reader` and `publication` are refused at their key, with that reason. Decision 30.

### 10.9 What `udb explain` and the trace hook show

**`udb explain`** (6.1) gains one line per routine, only when the datasource has a routed
standby or reader. Output for any other datasource stays byte-identical.

```
$ udb explain openOrders
function openOrders(customerId: Int): Int     datasource main (postgresql, standbys eu, us)
  called as: SELECT open_orders($1)            1 round trip
  route: standby                               reads Order; writes nothing
  …

$ udb explain payOrder
procedure payOrder(orderId: Int)              datasource main (postgresql, standbys eu, us)
  route: primary                               procedure; writes Product (logic.udb:39), Order (logic.udb:42)

$ udb explain recentViews
function recentViews(productId: Int): Int     datasource main (postgresql, standbys eu, us)
  route: primary                               reads ProductView, which is MemoryOnly (not replicated)
```

The summary table gets a `route` column; `--json` carries `route` and `reason`. `--deny`
gets nothing new.

**Trace hook** (6.3). Each event gains:

| Field | Values |
| --- | --- |
| `target` | `"primary"`, `"standby"` or `"reader"` |
| `standby` | its name from the schema (`"eu"`). Never a URL or host name. |
| `pinned` | why an eligible call went to the primary: `"after-write"`, `"lag"`, `"standby-error"`, `"transaction"`, `"no-standbys"`. Absent otherwise. |

The LSN checks of 10.5 are their own events.

### 10.10 Decided: udb sets replication up where it can, and verifies where it cannot

Decided by Nayan on 2026-12-11, after the first draft of this revision put it as an open
question: **support both.** udb creates replication itself where the infrastructure allows
it. Where it does not, udb falls back to reading and verifying the cluster that the
infrastructure set up.

So every declared thing in a `cluster` block is in one of two modes at each push:

- **apply**: push makes the server match the schema.
- **verify**: push changes nothing for that thing, compares it with the schema, and refuses
  on a difference, naming what to change and where (10.3).

The mode is chosen **per capability, not per cluster**. One push can apply `database`
settings and publications while verifying `system` settings, which is the normal case on a
managed host.

**What "create" can never cover.** A physical standby is always verify. No SQL statement
makes one (10.3), on any host. "udb sets up replication itself" therefore means: server and
database parameters, synchronous mode, physical slots, and logical replication end to end
(publication, subscription, its slot, the tables on the subscriber).

**How udb detects the mode.** By asking the server what the connected role may do, before
anything is changed. Never by guessing the host from a version string or a host name, and
never by trying a statement to see whether it fails: `ALTER SYSTEM` has no dry run and a
failed attempt at a subscription can leave a slot behind.

| Capability | **apply** when all of these hold | Read with |
| --- | --- | --- |
| `system`, `synchronous` | the role is superuser, or (15+) holds `ALTER SYSTEM` on that parameter; and (17+) `allow_alter_system` is on | `pg_roles.rolsuper`; `has_parameter_privilege(current_user, name, 'ALTER SYSTEM')`; `current_setting('allow_alter_system', true)` |
| `database` | the role owns the database or is superuser; for a superuser-only parameter, is superuser or (15+) holds `SET` on it | `pg_database.datdba`; `pg_settings.context`; `has_parameter_privilege(…, 'SET')` |
| Physical `slot` | the role has `REPLICATION` or is superuser; the **running** `max_replication_slots` has room | `pg_roles.rolreplication`; `pg_settings`; `pg_replication_slots` |
| `publication` | the role has `CREATE` on the database and owns every named table | `has_database_privilege(…, 'CREATE')`; `pg_class.relowner` |
| `subscription` | on the subscriber: superuser, or (16+) member of `pg_create_subscription` with `CREATE` on the database; its `connect env("NAME")` is set; the publication it names is declared in this schema file | `pg_has_role(current_user, 'pg_create_subscription', 'MEMBER')`; the environment |
| `standby` | never | |

Rules around the detection:

- **It is per parameter where PostgreSQL is.** A role granted `ALTER SYSTEM` on
  `synchronous_standby_names` only applies that one and verifies the rest of `system`.
- **Push says which mode it chose and why, first**, before any change:

  ```
  cluster main
    system        verify   role "app_owner" is not superuser and holds no ALTER SYSTEM grant
    synchronous   verify   same
    database      apply
    slot eu, us   apply
    publication   apply
    standby eu, us, dr   verify (always)
  ```

  `udb diff` prints the same table and changes nothing. The status reading (10.6) carries
  the mode per item, so the Studio shows "managed by udb" or "verified only" beside each.
- **Verify still refuses.** Falling back does not mean accepting whatever is there. A
  `system` parameter that differs in verify mode stops the push with the list of parameters
  to change at the provider. `--no-cluster` remains the only way past (10.3).
- **Mode is not remembered.** It is detected at each push. A role that gains a grant moves
  to apply on the next push; one that loses it moves to verify and nothing is undone.
- **What detection cannot see: an operator that overwrites.** Under Patroni or
  CloudNativePG the role may well be superuser, `ALTER SYSTEM` succeeds, and the operator
  rewrites the configuration at its next reconcile. No catalog says so. For that there is
  one explicit line, which detection never overrides upward:

  ```
  cluster {
    manage "verify"        // or "auto", the default
    …
  }
  ```

  `manage "verify"` puts every capability in verify mode whatever the role may do. There is
  no `manage "apply"`: demanding apply where the server refuses is just an error later.

Expected outcome per host, from the rules above (from memory, section 9):

| Host | `system` | `database`, slots, publication | `subscription` |
| --- | --- | --- | --- |
| Self-hosted, superuser | apply | apply | apply |
| Self-hosted, owner role without grants | verify | apply (slots: verify without `REPLICATION`) | verify before 16; apply with `pg_create_subscription` |
| Patroni, CloudNativePG | set `manage "verify"` | verify | verify |
| Amazon RDS, Google Cloud SQL, Azure | verify: no superuser, parameters live at the provider | apply | apply or verify, by the provider's admin role; decided by the probe, not by a list here |
| Amazon Aurora | verify | apply; standbys via `reader` | as RDS |

**Logical replication, when applied.** Declared on both datasources:

```
datasource main {
  …
  cluster {
    system { wal_level "logical" }
    publication orders_feed { tables Order, OrderLine }
  }
}

datasource reports {
  provider "postgresql"
  version  "17"
  url      env("REPORTS_URL")
  cluster {
    subscription orders_feed {
      from    main.orders_feed
      connect env("MAIN_REPLICATION_URL")    // how the reports server reaches main
    }
  }
}
```

This is the larger half of the decision, and it needs four things the repository does not
have. Each is stated with what is proposed, because "decided" settles that udb does this,
not yet how:

| Need | Today | Proposed |
| --- | --- | --- |
| The published tables must exist on the subscriber | A model is in exactly one datasource (`crates/udb-schema/src/caps.rs:155-167`); relations, rules and routines never cross one (`caps.rs:179-206`). | A subscription makes each published model a **mirror** in the subscribing datasource: push creates the table there with the same columns and primary key, without its foreign keys to tables that are not mirrored, its triggers, or its sequence defaults. The generated client of `reports` gets the model's read methods and no write methods. Decision 41. |
| Order across two servers | A push handles each datasource in turn, each its own transaction; a later one failing leaves the earlier ones applied (`crates/udb/src/main.rs:996-997`). | Logical replication does not carry DDL. For mirrored tables, push sends additions (a column, a table) to the **subscriber first** and removals to the **publisher first**. If the second half fails, replication keeps working on the old shape and the next push finishes. `ALTER SUBSCRIPTION … REFRESH PUBLICATION` runs after a table is added. |
| A password in a statement | `CREATE SUBSCRIPTION … CONNECTION '…'` carries one. The ledger stores every statement's text (`main.rs:529-536`). | The string is read from the environment, sent in that one statement, and recorded in the ledger as `CONNECTION env(MAIN_REPLICATION_URL)`. It is never printed. PostgreSQL itself keeps it in the subscriber's `pg_subscription`, readable by superusers; that is the server's catalog and not something udb writes, and it is said here so nobody is surprised. |
| A step that cannot roll back | `CREATE SUBSCRIPTION` with its slot cannot run in a transaction block and starts a table copy. | One of decision 33's recorded steps, run after the subscriber's schema transaction. If push stops midway, the status reading shows the half-made state as drift (a slot on `main` with no active consumer), and the next push completes or, with `--prune`, removes it. |

Limits that stay, and are shown rather than hidden:

- A subscriber accepts writes. udb's client refuses them on a mirror; SQL from elsewhere does
  not, and a conflict stops the apply worker. The status reading adds `pg_stat_subscription`
  (worker running, last received position) and the subscription's error counts.
- Sequences are not replicated. A mirror has no sequence default, so it cannot become the
  writer without a deliberate step outside this section.
- A logical subscriber is **not routed to** in this round. Its log positions are its own, so
  the check in 10.5 does not apply; reads of `reports` are ordinary reads of that datasource.
- `MemoryOnly` models and models without a primary key cannot be published (10.2).

**Logical replication, when verified.** The same schema text. Push creates nothing for the
capability in verify mode and checks instead: on the publisher, the publication exists with
exactly the declared tables; on the subscriber, `pg_subscription` has the subscription,
enabled, on that publication, its worker is running, and each mirrored table exists with the
declared columns. A person or the infrastructure runs the `CREATE` statements. Both ends
need not be in the same mode: publication applied, subscription verified is common.

What this decision costs, compared with verifying only:

- The mirror is new language, with effects beyond replication. It is the last and largest
  step of this section's build order (section 8, step 8e), and nothing before it waits on it.
- Push gains a privileged path that only some users can exercise, so each capability needs
  its tests in both modes: one container role that is superuser and one that is not.
- Two PostgreSQL containers are needed to test a subscription at all.

### 10.11 Tradeoffs

- **The schema now states facts about servers.** The same file is pushed to development
  (no standby), staging (one) and production (three). `--no-cluster` and unset `url`
  variables cover it, and both are things a person must remember. The alternative, one
  `cluster` block per environment selected by a variable, is more syntax and not proposed.
- **Push needs more privilege.** `ALTER SYSTEM` and slot creation need superuser or specific
  grants; reading status needs `pg_monitor`. Today a push needs only ownership of its
  objects. Where the privilege is missing that item falls back to verify (10.10), which
  keeps push usable and makes "applied by push" untrue on those hosts.
- **Verify-and-refuse couples deploys to cluster health.** That is the intent, and it is
  why `--no-cluster` exists.
- **A push is no longer one transaction** for a datasource with `system` or `slot`
  (decision 33). For one without, it is unchanged.
- **A slot is a liability.** A declared slot whose standby is gone holds WAL until the disk
  is full. Push creates slots, so the status view must show held WAL and drift (10.6), and
  `max_slot_wal_keep_size` belongs in `system`.
- **More connections, and that is part of the gain.** The TypeScript client holds one
  connection per routed standby; reads no longer queue behind writes on the one primary
  connection (review item 5). This is not a pool.
- **The routing default is safe, not maximal.** After a write, the next read may run on the
  primary.
- **Fallback moves load to the primary** when standbys are unhealthy.
- **Failover is not handled.** After a promotion the `pg_is_in_recovery()` check fails on
  the next connect and the client refuses to guess; verification fails at the next push; the
  status view shows a primary with no standbys. All three say so; none repairs it.
- **Testing needs a real standby.** A primary and one streaming standby in throwaway
  containers, behind a new `UDB_PG_REPLICA_URL`, skipped when unset. Invariants:
  (1) no write statement ever reaches a standby connection (a fake adapter proves it, no
  server); (2) with replay paused on the standby, a read after a write returns the write;
  (3) for a datasource without `cluster`, the generated clients, the push plan and the
  statements sent are byte-identical to today's; (4) a push with the standby stopped changes
  nothing and names the standby; (5) pushing the same `cluster` block twice plans nothing
  the second time; (6) no URL, host or connection string appears in the ledger, the status
  document or a generated file.

### Decisions needed (10)

24. *(revised)* A `cluster` block in the datasource with named `standby` entries
    (recommended, and what the second call asks), replacing `replicas env("NAME")`?
25. *(revised)* The second call is read here as PostgreSQL's own replication: Nayan spoke of
    replicas and their status. Citus stays under decision 30. Confirm.
26. Read-your-writes by LSN check within one client as the default (recommended), skipped
    when the schema's own `synchronous` line already guarantees it?
27. Default `lag` when a standby gives none: `5s`, another value, or required?
28. Read-only transactions, `db.read(…)` and `as(…, { read: true })`, in this round? If yes,
    may `auth from Model` read the identity row from a standby, or must it go to the primary?
29. Functions proven read-only go to a standby automatically (recommended), or only when
    marked in the source?
30. With `@@shard`: allow `system`, `database` and unrouted standbys, refuse routing and
    publications until tested on a multi-node Citus cluster (recommended)?
31. When no standby is usable: fall back to the primary (recommended), or fail?
32. Push applies `system` by `ALTER SYSTEM` and `database` by `ALTER DATABASE … SET`
    (recommended), never restarts a server, and reports what waits for a restart?
33. Cluster steps run outside the push transaction as recorded, idempotent steps, and
    `AGENTS.md` is amended as for decision 9 (recommended)? `migrate deploy` reads the
    schema for them?
34. A declared standby that is missing, slotless or over its `lag` refuses the push
    (recommended), with `--no-cluster` as the explicit way round and for development? Or
    warn only?
35. **Decided 2026-12-11: both.** udb sets replication up where the infrastructure allows
    it and otherwise reads and verifies what the infrastructure set up. The mode is detected
    per capability from the connected role's privileges (10.10). Physical standbys are
    always verified.
36. Routing is executed by the generated client; a proxy is supported only behind `reader`
    (recommended)?
37. One cluster reading: added to the `udb stats` sample, shown by the Studio through `udb`
    as metrics are today, and exposed as `db.cluster.status()` in generated clients
    (recommended)? Or should applications feed a Studio directly?
38. **Decided with 35:** where the role may not `ALTER SYSTEM`, `system` is verified and a
    difference refuses the push. Still open: `manage "verify"` as the explicit override for
    operator-managed servers (recommended), which detection cannot see.
39. Parameters, slots and publications that are live and not in the schema: reported, and
    removed only with `--prune` (recommended)?
40. `system` inside a `standby`, applied over the standby's `url`: in this round, or later?
41. On the subscribing datasource, published models become read-only **mirrors** created by
    push (recommended), or each must be written out there as a model of its own?
