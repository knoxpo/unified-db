# Semantics

What a redis datasource guarantees and what it does not: one call is atomic and has no rollback, several calls are not atomic together, and a write that an action makes to Redis is queued in PostgreSQL and delivered at least once.

## What is atomic

Every model operation and every routine is one function call, and Redis runs a function without interleaving any other command.

| Unit | Atomic | Notes |
| --- | --- | --- |
| One client call: `get`, `set`, `create`, `update`, `find`, `count`, `delete`, `ttl`, `expire` | yes | A row, its unique values and its index entries change together. A reader sees the old row or the new one, never a mix. |
| One delete with its `Cascade` and `SetNull` children | yes | Rows that must stop it (`Restrict`) are looked for first, so nothing is removed when one does. |
| One routine call | yes, for readers | Nothing reads a part of it. See the next section for what a failure leaves. |
| One chunk of a `chunk` loop | yes | The same as a routine call. |
| One write queued by an action, when it is made | yes | One call of the library's `apply`. |
| A library load during a push | yes | `FUNCTION LOAD REPLACE` is one command. |
| The record of a push | yes | One `MULTI`: the record, the history entry, and clearing `building`. |

## What is not

**A call has no rollback.** Redis does not undo the earlier writes of a function that fails. The library and the schema check keep this from mattering in two ways:

- Every model operation checks everything that can refuse it (types, enum values, required fields, taken unique values, missing parents, `Restrict` children) before its first write command.
- In a routine, a `raise` that is reachable after a write is refused when the schema is read.

What remains: a routine that makes two writes, where the library refuses the second at run time (a taken unique value, a missing parent, an integer out of range), leaves the first one made.

**Several calls are not one unit.** The generated redis clients have no transaction: no `tx`, no `read`, no `as`. Each call stands alone.

- Reading a row and writing it back is two calls. The store example's rate counter does this (`get`, then `set` with `hits + 1`), and two clients doing it at once can lose a count. To change a row from its own values in one step, write a `fn` for it; see [Functions](/docs/redis/functions).
- The calls of a `chunk` loop are not atomic together. Another client's writes may fall between two chunks, and a call that fails leaves the chunks before it made.
- A push is steps, not a transaction. See [Push](/docs/redis/push).

**Nothing spans two datasources.** A relation, a rule or a routine never reaches a model of another datasource; the schema refuses it. PostgreSQL and Redis are never one transaction.

**Durability is the server's.** Whether a write survives a restart is the Redis server's persistence setting. The schema does not set it and no command checks it.

**Other clients go around the library.** A write made with plain Redis commands, or by the Studio's record editor, checks nothing and updates no unique value and no index entry.

## Expiry and exactness

Redis removes an expired row without telling anyone, so its unique and index entries stay behind. Reads stay exact all the same: every row an entry names is loaded and compared with the entry, and an entry whose row is gone or has other values gives nothing and is removed. A unique value held only by such an entry is free.

The cost is that dead entries take memory until a read or a write touches them, and a query pays one `HGETALL` for each dead entry it passes.

## Actions: PostgreSQL first, then Redis

An action runs in a PostgreSQL datasource. It cannot read a redis model. It can `set` a whole row of one or `delete` one by its key, inside `afterCommit`, which says when the write happens. From `examples/store/logic.udb`:

```udb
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

The values are taken inside the transaction. The write is made after it commits. `udb explain` says so:

```text
$ udb explain examples/store/schema.udb signIn
action signIn(customerId: Int, token: Text)    datasource store (postgresql)
  call  BEGIN; SELECT public."signIn"($1, $2); COMMIT
  cost  1 transaction; then the drain: 1 read of the outbox, and 1 FCALL and 1 DELETE per queued write. The two are not one transaction: a write Redis refuses stays queued
  let customer = one(Customer where …)
      reads "customers" by its condition: PostgreSQL plans it when it runs
      the first row found, or none
  if (…)
    raise "no such customer"
        fails the call and rolls its transaction back
  afterCommit(…)
    set SessionCache { … }
        queues one row of _udb_outbox in this transaction; version: the clock
        after the commit a drain makes it: FCALL udb_tasks_apply, one round trip, and one DELETE of the outbox row
```

The syntax and the rules of `afterCommit` are in [Outbox](/docs/language/outbox).

### The outbox

`udb push` creates the table `public._udb_outbox` in each PostgreSQL datasource whose actions write Redis: `id`, `v` (the version), `op` (the write as JSON: datasource, model, key, fields and values in their stored text), `attempts`, `error` and `at`.

1. **Queue.** The action's function inserts one outbox row per redis write, in the action's own transaction. They commit or roll back with everything else. An action that raises queues nothing.
2. **Drain.** After the commit, the queued rows are taken in version order, a hundred to a PostgreSQL transaction. Each is made by one `FCALL udb_<datasource>_apply` and then deleted from the outbox.
3. **Apply.** The library makes the write only when its version is newer than the one the redis row holds. Otherwise it answers `0` and changes nothing.

Who drains:

- The generated client, right after an action that queues writes commits. The action's call returns once the drain has run.
- `udb outbox drain FILE`, for what a client that died, or a Redis that was down, left behind. `--watch` keeps draining once a second.

One drain runs at a time for a database: it takes a PostgreSQL advisory lock, and another drain waits for it up to five seconds.

### Versions

A version is a whole number. The library compares versions and does not know how they were made. The datasource picks:

| `outbox` | The version | Newest means |
| --- | --- | --- |
| `"clock"` (default) | PostgreSQL's clock in microseconds when the write is queued, times 1000, plus the write's place in its action. | The latest clock reading. This is the order the writes were queued in, which is not always the order their transactions committed in. |
| `"counter"` | The server's timeline times 10^15, plus a counter kept in one row of `_udb_outbox_counter`. | The latest commit. An action holds the counter row from its first queued write to its commit, so actions that write Redis take turns. The timeline grows with every promotion, so what a new primary queues after a failover is newer than anything the old one did. |

With `"counter"`, only the actions of one PostgreSQL datasource may write the redis datasource; two counters would give versions that say nothing about each other, and the schema refuses it.

Where the version is kept in Redis:

- A row made by an action holds it in the hash field `@v`.
- A row deleted by an action leaves it in the string `<prefix>@gone:<key>`, which expires after seven days.

### Delivery guarantees

**If PostgreSQL commits, every queued write is made at least once, or it stays in the outbox with its error.** Nothing is dropped silently.

- **At least once.** A drain that dies between the `FCALL` and the commit that deletes the outbox row makes the write again next time. The version makes that harmless: a write that is not newer changes nothing.
- **Order does not matter per row.** Writes that arrive out of order, or twice, leave the same row: the newest version wins. Once a write is made, older queued writes of the same redis row are deleted from the outbox with it.
- **A failed write does not block the rest.** It is recorded with its attempt count and the server's error, stays queued, and the drain goes on.
- **A Redis that is down loses nothing.** The rows wait in PostgreSQL.

What is not guaranteed:

- **No shared instant.** Between the commit and the drain, a reader sees PostgreSQL's new state with Redis's old one. This is not closed by anything here; the two are not one transaction.
- **No atomicity across queued writes.** Two redis writes of one action are two calls. A reader can see one made and the other not yet, and one can fail while the other succeeds.
- **A write can stay stuck.** One the library refuses every time (another row holds its unique value, say) stays queued until someone resolves it. `udb outbox status` lists it.
- **Versions are forgotten.** A row that expired by `@@ttl`, or that a client deleted directly, leaves no version, and a deleted row's version is kept seven days. An older queued write that arrives after that is applied and brings the row back.
- **Direct writes are outside the versions.** A client's own `set` or `update` keeps whatever version the row had and is not compared with anything. A queued write with a newer version later overwrites it.

When the drain after an action cannot make every write, PostgreSQL stays committed and the caller is told:

```text
action `signIn`: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: …
```

In TypeScript this is a thrown `UnifiedDbError` with the code `Transport`, so the action's result is not returned although its transaction committed. In Go it is an `*ActionError`, returned beside the result.

### Watching the outbox

```sh
udb outbox status schema.udb
udb outbox drain schema.udb
udb outbox drain schema.udb --watch
```

`status` prints how many writes wait, how old the oldest is, and up to twenty that were tried and failed:

```text
1 writes wait, the oldest queued 12s ago
failed 1 times: Seen: Redis: UDB:Conflict Seen: name is taken …
```

`drain` prints what it made, and exits 1 when a write could not be made:

```text
made 1 writes
queued redis writes: 1 could not be made and stay queued; the first: …
```

The shapes of these lines are the code's; the figures and the error text shown are illustrative, and the text after the conflict message is the server's own. A datasource whose schema was never pushed answers `no outbox: push the schema first`. No address is printed.

### What an action may write

- Only `set` of a whole row and `delete` by key. Both are safe to make twice.
- A model with a key of one field. A key of several fields is refused: `an action cannot write it to redis yet`.
- Columns of `Bool`, `Int`, `Float`, `Text`, `Varchar`, an enum, `Timestamp` and `Uuid`; the key not `Bool`, `Float` or `Timestamp`. Others are refused the same way.
- One redis datasource per action.
- An action that queues writes is called on the client itself, not inside a transaction: the write is made after the commit, and there would be no commit to follow.

## Efficiency

What each operation costs, from the commands the library runs. `udb explain` prints the same for a routine.

| Operation | Round trips | Commands on the server |
| --- | --- | --- |
| Read by key | 1 | `HGETALL`, O(fields) |
| Read by unique value | 1 | `HGET`, then `HGETALL` |
| Read along an index | 1 | `ZRANGEBYLEX`, O(log N + M), then `HGETALL` per entry |
| Write a row | 1 | `HGETALL` of the old row; per unique set an `HGET` to see it is free, an `HDEL` of the old entry and an `HSET`; per index a `ZREM` and a `ZADD`, O(log N); per relation an `EXISTS`; `DEL` and `HSET` of the row; `EXPIRE` with `@@ttl` |
| Delete a row | 1 | Per model that refers to it, an index read; then per row removed an `HDEL` per unique set, a `ZREM` per index and a `DEL` |
| A routine | 1 | Everything it does, inside the one call |
| A `chunk` loop | 1 per chunk | Each call reads at most the chunk's rows |
| An action's redis write | the action's transaction, then per write 1 `FCALL` and 1 `DELETE` in PostgreSQL | One `apply` |

Things that cost more than they look:

- **A function blocks the server.** While one runs, no other client is served. A query without `take`, a `count`, an aggregate and a loop without `chunk` all read every matching row inside one call.
- **`skip` reads what it skips.** An offset page costs every row before it, which is why `skip + take` is bounded by the model's `max`. A cursor page costs its own rows.
- **A residual condition is paid per row.** A condition no index orders is checked on each row the index gave, after loading it.
- **One index is one key.** Every write of a row is O(log N) in each of its indexes, and the key cannot be spread over several servers.
- **Values are tagged JSON text.** Each field carries its tag, which costs bytes on every field of every row.
- **The drain is sequential.** Queued writes are made one `FCALL` at a time.
