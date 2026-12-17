# Actions and the outbox

An action is an operation a client runs by name. It runs in one PostgreSQL datasource and is the one routine that may also write models of a Redis datasource: those writes are queued in PostgreSQL with the action's own transaction, in a table called the outbox, and made in Redis after it commits.

```udb
// Actions are run by a client. Each runs in the store database. A `set` or `delete` of a
// redis model is not part of that transaction, and `afterCommit` says so: its values are
// taken in the transaction and the write is made after the store commits. A session that
// fails to write leaves the store as the action left it.
@action
fn signIn(customerId: Int, token: Text): Customer {
  let customer = findOne(Customer, { id: customerId })
  if (customer == null) {
    raise("no such customer")
  }
  afterCommit(() => set(SessionCache, { token: token, customerId: customer.id }))
  return customer
}

@action(in: store)
fn signOut(token: Text) {
  afterCommit(() => delete(SessionCache, { token: token }))
}

// A read the model API could make too, kept in the schema under a name.
@action
fn ordersOf(customerId: Int): Order[] {
  return findMany(Order, { customerId: customerId })
}
```

The two databases are not one transaction. What the outbox gives instead is stated under [Delivery](#delivery).

## Declaring an action

```text
@action
fn name(p: Type, …) { … }

@action(in: datasource)
fn name(p: Type, …): Result { … }
```

| Part | Forms |
| --- | --- |
| Attribute | `@action`, or `@action(in: datasource)` to name the PostgreSQL datasource it runs in |
| Result | none; `: Type`, a value; `: Model`, one row or none; `: Model[]`, rows in primary key order |
| Body | every statement of a routine ([Functions](/docs/language/functions#statements)), and `afterCommit` |

Returning:

- `: Type` returns a value: `return count(Order, { customerId: customerId })`.
- `: Model` returns a row variable: `let customer = findOne(Customer, …)` then `return customer`. A row that found nothing is returned as none.
- `: Model[]` returns `findMany(Model, …)`, or a variable that holds one. It takes no order and no limit.
- An action with a result must end every path with `return` or `raise`. One without a result cannot return a value.
- A result `: Model` or `: Model[]` whose model has a `File` or `Vector` column is refused.

### Which database runs it

An action runs in one PostgreSQL datasource:

- the one it names with `in:`, which must be a declared PostgreSQL datasource;
- otherwise the datasource of the PostgreSQL models it uses;
- otherwise the schema's only PostgreSQL datasource.

An action that names no PostgreSQL model, in a schema with several PostgreSQL datasources, must say `in:`. Every PostgreSQL model an action names is in that one datasource, and a model of a second one is refused where it is written:

```text
`Audit` is in datasource `other` and this action already uses `main`; an action runs in one postgresql database
```

A routine cannot call an action: `` `signIn` is an action; a client calls it ``. An action cannot be named like another routine.

## afterCommit

```udb
@action
fn swap(customerId: Int, stale: Text, fresh: Text): Int {
  afterCommit(() => {
    delete(SessionCache, { token: stale })
    set(SessionCache, { token: fresh, customerId: customerId })
  })
  return count(Order, { customerId: customerId })
}
```

`afterCommit(() => …)` holds the Redis writes of an action: one statement, or a block of them. Its values are evaluated inside the transaction; the writes are made after it commits.

| Inside | Meaning |
| --- | --- |
| `set(RedisModel, { field: value, … })` | replaces the whole row, with its unique values and index entries. Every required column must be given; an optional column left out takes its default, or null |
| `delete(RedisModel, { key: value })` | deletes the row with that key |

Rules, each refused where it is written:

- `afterCommit` exists only in an action, holds at least one statement, and holds nothing but `set` and `delete` of Redis models.
- In a `fn`, a `set` or `delete` of a Redis model outside `afterCommit` is an error that says to wrap it.
- One `afterCommit` cannot sit inside another, nor inside a `batch`.
- A Redis model is reached only by `set` and `delete`. An action cannot read Redis.
- `set` on a PostgreSQL model is refused: use `insert` or `update`.
- A Redis row is deleted by its key alone: `delete(SessionCache, { token: token })`.
- An action writes one Redis datasource.

### What a Redis model must be for an action to write it

- Its key is one field.
- Its columns are `Bool`, `Int`, `Float`, `Text`, `Varchar`, an enum, `Timestamp` or `Uuid`. A `Json`, `Bytes`, `Decimal`, `Date`, `Time`, `Interval`, `Timestamp(p)` or list column is refused: `` `Blob.v` is Json; an action cannot write it to redis yet ``.
- Its key is not `Bool`, `Float` or `Timestamp`.

`ProductCache` in `examples/store` has a `Text[]` column, so no action writes it; the example writes it from the key-value client instead.

## The outbox

`udb push` creates the table `public._udb_outbox` in a PostgreSQL datasource whose actions write Redis. A model cannot take its name.

| Column | Holds |
| --- | --- |
| `id` | a UUID |
| `v` | the write's version, an integer |
| `op` | the write as JSON: the Redis datasource, the model, the row's key, and the values of a `set` or the key of a delete |
| `attempts` | how many times a drain tried it and failed |
| `error` | the last failure, at most 500 characters |
| `at` | when it was queued |

::figure outbox

How an action runs (`crates/udb/src/logic.rs`, `crates/udb/src/outbox.rs`):

1. `udb push` compiles the action to one PL/pgSQL function. Everything in the body is evaluated there, the values of a `set` included.
2. A `set` or `delete` of a Redis model writes nothing to Redis. It inserts one row into the outbox. That row commits, or rolls back, with everything else the action did.
3. What Redis could not take is refused in the database, before the commit: a null key, a null for a required column.
4. The client calls the function in one transaction and commits it.
5. The client then **drains** the outbox: it takes the queued writes in version order, a hundred to a transaction, makes each by one call of the Redis datasource's function library (`FCALL udb_DATASOURCE_apply`), and deletes its row.

`udb explain` shows the two halves:

```text
action signIn(customerId: Int, token: Text)    datasource store (postgresql)
  call  BEGIN; SELECT public."signIn"($1, $2); COMMIT
  cost  1 transaction; then the drain: 1 read of the outbox, and 1 FCALL and 1 DELETE per queued write. The two are not one transaction: a write Redis refuses stays queued
  …
  afterCommit(…)
    set SessionCache { … }
        queues one row of _udb_outbox in this transaction; version: the clock
        after the commit a drain makes it: FCALL udb_tasks_apply, one round trip, and one DELETE of the outbox row
```

## Delivery

Stated as the code has it, with nothing rounded up.

- **Not one transaction.** PostgreSQL commits first; Redis is written after. Between the two a reader sees PostgreSQL's new state and Redis's old one.
- **If the action raises**, PostgreSQL commits nothing and nothing is queued.
- **If Redis cannot be reached, or the library refuses a write**, PostgreSQL is already committed. The write stays in the outbox with its error and a count of attempts. The next drain, by any client or by `udb outbox drain`, tries it again.
- **At least once.** A write may be made more than once: a drain that makes a write and fails before deleting its row leaves the row for the next drain.
- **Repeats and reordering change nothing.** Every queued write carries a version. The library makes a write only when its version is newer than the one the Redis row holds, and a `delete` leaves its version behind for seven days. So an older `set` that arrives late neither undoes a newer one nor brings a deleted row back, however often and in whatever order writes arrive.
- **One failure does not block the rest.** A write that fails is recorded and the drain goes on with the writes behind it. A failed write is not retried within the same drain.
- **Superseded writes are dropped.** A write that is made also removes the older queued writes of the same Redis row: the library would refuse them as older.
- **One drain at a time.** A drain takes an advisory lock for the database. Another waits for it up to five seconds; past that the caller is told the writes are still queued.
- **Nothing drains by itself.** There is no background worker in the database. A queued write is made when a generated client drains after an action, when a program calls the client's drain, or when `udb outbox drain` runs.

A direct write by the key-value client keeps the row's version on `set` and `update`; a direct `delete` removes the row and leaves no version behind.

## Versions

The Redis datasource picks what a version is, with its `outbox` key. Both kinds are built; a datasource uses one.

```udb
datasource tasks {
  provider "redis"
  url      env("TASKS_REDIS_URL")
  outbox   "clock"
}
```

| | `outbox "clock"` (the default) | `outbox "counter"` |
| --- | --- | --- |
| A version is | the PostgreSQL server's clock in microseconds, then the write's place in its action | the server's timeline, then a counter kept in one row of `_udb_outbox_counter` |
| Two actions that write one Redis row | ordered by the clock, not by which committed first | ordered as they committed: the second waits for the first |
| Actions that write Redis | run side by side | take turns, from an action's first Redis write to its commit |
| After a failover | to a server whose clock is behind, writes are refused as older until it catches up | every write of the new primary is newer than every write of the old one |
| A clock set back on the same server | the same refusal | no effect |
| Several PostgreSQL datasources writing one Redis datasource | allowed | refused where the schema is read: two counters say nothing of each other |

- With `"counter"`, a version is `timeline × 10^15 + counter`. The timeline grows with every promotion of a standby and every point-in-time recovery. It is the epoch of physical replication only: a database that takes over through logical replication has a timeline of its own and is not covered.
- `outbox` on a PostgreSQL datasource is refused.
- Changing a datasource from one kind to the other is not handled. Its Redis rows keep the versions they have, and a clock's is always the larger number, so after `"clock"` to `"counter"` the rows that actions wrote before refuse every write until they are deleted directly and the seven days a delete is remembered have passed.

## Draining by hand

```sh
udb outbox status schema.udb          # how many writes wait, and the ones that failed with their errors
udb outbox drain schema.udb           # make them; exits 1 when one cannot be made
udb outbox drain schema.udb --watch   # keep draining, once a second, until stopped
```

Both read each datasource's URL from the variable the schema names. The generated clients drain after each action and expose the drain on its own: see [TypeScript](/docs/clients/typescript) and [Go](/docs/clients/go).

## Limits

- An action that writes Redis cannot be called inside a client transaction or `as`: nothing has committed there when it returns, and the client refuses it. An action that only uses PostgreSQL can, and is part of that transaction.
- Under database rules an action runs as its caller, so row rules apply to what it reads and writes. The outbox has no policy of its own: the role that runs an action must be able to insert into `_udb_outbox`, and the one that drains to read and delete.
- A write that depends on another row's, such as a child whose parent the same action sets, is refused by the library until that one is made, and is made by a later drain.
- An action cannot read Redis, and cannot write a Redis model with a key of several fields or a column outside the list above.
- A `@@tenant` model in an action is refused at push, as in any routine.
- The outbox table is never published by a `cluster` publication: a publication lists models, and the outbox is not one.
