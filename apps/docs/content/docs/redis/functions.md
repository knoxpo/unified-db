# Functions

A `fn` whose models are all in one redis datasource is compiled to Lua and loaded into the server as a Redis Function. A client runs it with one `FCALL`, and Redis runs it alone.

The syntax of `fn` is in [Functions](/docs/language/functions). This page says what the routine becomes on the server, what it may not do there, and how to see it.

## The library

`udb push` builds one Lua library per redis datasource, named `udb_<datasource>`, and loads it with `FUNCTION LOAD REPLACE`. It has three parts:

1. A table of the datasource's models: key prefix, key fields, each field's type, enum values and default, the unique sets, the indexes, the relations and `@@ttl`.
2. The runtime: the model operations (`udb_<datasource>_get`, `_set`, `_create`, `_update`, `_find`, `_count`, `_delete`, `_ttl`, `_expire`), `_apply` for writes queued by actions, and `_reindex` and `_refield` for a push.
3. One function per routine: `udb_<datasource>_fn_<name>`.

Actions are not in the library: an action runs in PostgreSQL. Triggers are refused on Redis: ``a trigger is not supported on datasource `cache` (redis)``. A write by any other Redis client would bypass one.

The store example has no routine on its redis datasource; its `fn` routines run in PostgreSQL. The examples on this page use this schema:

```udb
datasource cache {
  provider "redis"
  url      env("CACHE_URL")
}

model Visit in cache {
  id         Uuid      @id @default(uuid())
  token      Text      @unique
  customerId Int
  at         Timestamp @default(now())
  note       Text?

  @@index([customerId, at])
}

// How many visits a customer has.
fn visits(customerId: Int): Int {
  return count(Visit, { customerId: customerId })
}

// Removes every visit of a customer, in one call.
fn forget(customerId: Int) {
  delete(Visit, { customerId: customerId })
}

// Checks first, then writes: nothing can fail after the update.
fn annotate(token: Text, note: Text) {
  let visit = findOne(Visit, { token: token })
  if (visit == null) {
    raise("no such visit")
  }
  update(Visit, { id: visit.id }, { note: note })
}

// Three rows a call; the client repeats the call until the rows are done.
fn mark(customerId: Int, note: Text) {
  chunk(3, findMany(Visit, { customerId: customerId }), (v) => {
    update(Visit, { id: v.id }, { note: note })
  })
}
```

## Seeing what a routine becomes

`udb explain FILE` reads the schema file alone. Nothing is connected to and nothing is measured.

```text
$ udb explain visits.udb
function visits(customerId: Int)    datasource cache (redis)    1 statements reach the data, 0 loops    FCALL udb_cache_fn_visits 0 <16 random bytes> <customerId>
procedure forget(customerId: Int)    datasource cache (redis)    1 statements reach the data, 0 loops    FCALL udb_cache_fn_forget 0 <16 random bytes> <customerId>
procedure annotate(token: Text, note: Text)    datasource cache (redis)    4 statements reach the data, 0 loops    FCALL udb_cache_fn_annotate 0 <16 random bytes> <token> <note>
procedure mark(customerId: Int, note: Text)    datasource cache (redis)    2 statements reach the data, 1 loops    FCALL udb_cache_fn_mark 0 <16 random bytes> <customerId> <note> <where the call before stopped>
```

With a routine's name it shows the call, the cost, the path each query takes with the commands that path runs, and the Lua that push loads:

```text
$ udb explain visits.udb annotate
procedure annotate(token: Text, note: Text)    datasource cache (redis)
  call  FCALL udb_cache_fn_annotate 0 <16 random bytes> <token> <note>
  cost  1 round trip; the function runs alone on the server, so nothing reads a part of it; a failure after a write undoes nothing
  let visit = one(Visit where …)
      by the unique value (token): HGET Visit@unique:token, O(1); then HGETALL Visit:<key>, O(fields)
      the first row found, or none
  if (…)
    raise "no such visit"
        fails the call; the schema allows it only before the first write
  update Visit … where …
      by the key (id): HGETALL Visit:<key>, O(fields)
      per row: HGET ×1 (each unique value must be free), O(1); HDEL ×1, O(1); ZREM ×1, O(log N); DEL and HSET Visit:<key>, O(fields); HSET ×1 (unique values), O(1); ZADD ×1 (index entries), O(log N)
  emitted
    | F["annotate"] = function(v_token, v_note)
    | local v_visit = scan(M["Visit"], {{"token", "==", encv("Text", v_token) or NULL}}, {take = 1, })[1]
    | v_visit = v_visit and v_visit[2]
    | if truthy(isnull(v_visit, true)) then
    | fail("Raised", "no such visit")
    | end
    | for _, hit in ipairs(scan(M["Visit"], {{"id", "==", encv("Uuid", fld(v_visit, "id")) or NULL}}, {})) do
    | local r1 = hit[2]
    | update(M["Visit"], hit[1], r1, {["note"] = encv("Text", v_note) or NULL})
    | end
    | end
    | routine("annotate", {"Text", "Text"}, nil, F["annotate"])
```

Redis has no planner to ask. Each query is shown with the path the library takes, chosen as the library chooses it, and the complexity Redis documents for each command. These are bounds, not measurements.

`scan`, `update`, `fld`, `encv` and `fail` are the runtime's helpers. `scan` is the same function the clients' `find` runs, so a routine's query takes the same paths as a client's; see [Keys and models](/docs/redis/keys-and-models).

## The call

```text
FCALL udb_cache_fn_visits 0 <16 random bytes> <customerId>
```

- The first argument is 16 random bytes in hex. Every `uuid()` default the call fills is derived from them, since Lua has no secure randomness.
- Each parameter follows as its stored text: `{"Int":7}`, `{"Text":"a"}`, `"Null"`. An argument of another type is refused: `visits: argument 1 is Text, not Int`.
- A function answers its result as stored text, or nothing for null. A procedure answers nothing.

::tabs client

::tab TypeScript

```ts
import { createClient, visits, forget, annotate, mark } from "./unified_db.ts";

const n = await visits(db, { customerId: 7 }); // bigint | null
await annotate(db, { token: "abc", note: "seen" });
await mark(db, { customerId: 7, note: "seen" }); // returns when every chunk is done
await forget(db, { customerId: 7 });
```

::tab Go

```go
n, err := db.Visits(ctx, 7) // *int64; nil when it returns null
err = db.Annotate(ctx, "abc", "seen")
err = db.Mark(ctx, 7, "seen") // returns when every chunk is done
err = db.Forget(ctx, 7)
```

::end-tabs

In Go a parameter may not be named `ctx`, `d`, `text`, `err` or `out`; the generator says so and asks for another name.

## Atomicity

Redis runs a function without interleaving any other command. So for one call:

- no other client sees a part of what it wrote;
- a row, its unique values and its index entries change together;
- everything it reads is one consistent state.

What a function does not have is rollback. Redis does not undo the earlier writes of a call that fails. The schema check makes up for it with one rule: **nothing may fail after a write**. A `raise`, or a call of a routine that can raise, that is reachable after an `insert`, `update` or `delete` is refused when the schema is read:

```text
raiseafter.udb:routine `bump`: this `raise` can fail after a write was made, and Redis does not undo a write; move the checks before the first write
```

The body of a loop counts twice: its second run comes after what its first run wrote. `annotate` above is accepted because its `raise` comes before its only write.

What the schema cannot see is said here: a later write of the same call that the library refuses at run time (a taken unique value, a missing parent, an integer out of range) leaves the earlier writes of that call made.

## Queries inside a routine

Each condition is split when the schema is read. `Model.field == value` and ranges (`<`, `<=`, `>`, `>=`) joined by `&&` are what a key or an index can answer. The rest is compiled to a Lua function that is checked on each row the path gave.

A query that no key, unique value or index answers is refused in the schema, naming the field and what would answer it:

```text
noindex.udb:routine `n`: `S.tier` has no index on datasource `cache` (redis); add `@@index([tier])` or query by `id`
```

`count`, `exists`, `sum`, `min` and `max` read every matching row to answer. `exists` stops at the first.

## Loops

A loop over rows without `chunk` reads every matching row, puts them in key order, and runs its body on each, all inside the one call. `udb explain` marks it:

```text
every matching row is read, then put in key order, before the body runs: unbounded, in the one call
```

That is one round trip and atomic. It also holds the server for as long as the rows take: nothing else runs on a Redis server while a function does. It is accepted, not refused.

### `chunk`

`chunk` bounds one call. The loop is compiled to a function that takes one more argument, where the call before stopped:

```text
$ udb explain visits.udb mark
procedure mark(customerId: Int, note: Text)    datasource cache (redis)
  call  FCALL udb_cache_fn_mark 0 <16 random bytes> <customerId> <note> <where the call before stopped>
  cost  1 round trip for every 3 rows; each call runs alone on the server, the calls together do not
  for (v in Visit where … chunk 3)
      along the index (customerId, at), equality on customerId: ZRANGEBYLEX Visit@index:customerId,at, O(log N + M) for the M entries in that range of N; then HGETALL per entry, O(fields)
      at most 3 rows a call, in the order of the index; the call answers where it stopped and the client calls again from there
      not atomic across calls: another client's writes may fall between two chunks, and a failure leaves the chunks before it made
    update Visit … where …
        by the key (id): HGETALL Visit:<key>, O(fields)
        per row: HGET ×1 (each unique value must be free), O(1); HDEL ×1, O(1); ZREM ×1, O(log N); DEL and HSET Visit:<key>, O(fields); HSET ×1 (unique values), O(1); ZADD ×1 (index entries), O(log N)
  emitted
    | F["mark"] = function(v_customerId, v_note, cursor)
    | local hits, last = scan(M["Visit"], {{"customerId", "==", encv("Int", v_customerId) or NULL}}, {take = 3, after = cursor, })
    | for _, hit in ipairs(hits) do
    | local v_v = hit[2]
    | for _, hit in ipairs(scan(M["Visit"], {{"id", "==", encv("Uuid", fld(v_v, "id")) or NULL}}, {})) do
    | local r2 = hit[2]
    | update(M["Visit"], hit[1], r2, {["note"] = encv("Text", v_note) or NULL})
    | end
    | end
    | do return last end
    | end
    | routine("mark", {"Int", "Text"}, nil, F["mark"], true)
```

How it runs:

- Each call reads at most that many rows along the index that answers the loop, starting after the cursor, runs the body on each, and answers the index entry it stopped at as hex, or nothing at the end.
- The generated client sends an empty cursor first and calls again with each answer until none comes. `mark(db, …)` and `db.Mark(ctx, …)` return when the rows are done.
- The rows of a chunk are read before its body runs, so what the body writes does not move the place the next call starts from.
- The rows come in the order of the index, not of the key as in a plain loop.

What it does not give:

- **Each call is whole; the calls together are not.** Another client's writes may fall between two chunks. A call that fails leaves the chunks before it made, and the client stops there.
- A row written behind where the loop has reached is done; one written before it is not.
- A row the body moves forward in that index, by changing an indexed field to a later value, is met again.

The schema refuses, where it is read:

- a statement beside the loop: ``a loop with `chunk` is the whole body of a procedure: each call handles one chunk and the client repeats it, so a statement beside it would run with every chunk``;
- a `return` inside it, and `chunk` in a function that returns a value;
- a routine that calls the procedure: it would run the first chunk only;
- `chunk` in PostgreSQL, where a loop runs inside one transaction.

### `batch`

`batch` is PostgreSQL's: it proves that a loop body can run as set-based SQL statements. On Redis there is no set-based statement to rewrite to, and it is refused:

```text
b.udb:12:9: `batch` over redis datasource `cache` is not supported yet: a redis loop is one function call already
```

Use a plain loop for one atomic call, or `chunk` for bounded calls.

## Values and arithmetic

- A routine computes with `Bool`, `Int`, `Text`, `Varchar`, `Uuid`, `Timestamp` and enums. A parameter, a result or a `let` of another type is refused. So is a `Float` literal.
- Lua numbers are doubles. Integer arithmetic is exact or an error: an operand or result outside ±2^53 fails the call with `UDB:Range integer out of exact range`. A value is never silently rounded.
- `/` and `%` truncate toward zero. Division by zero fails the call with `UDB:Range division by zero`.
- A comparison or arithmetic with null is null, and `&&`, `||` and `!` are three-valued, as in SQL. An `if` runs its body only when the condition is true.
- Text compares by bytes.
- The built-ins a redis routine may call are `now`, `coalesce`, `length`, `abs`, `concat` and `epochSeconds`: the ones whose meaning does not depend on the server. `now()` is the server's clock in microseconds. `length` counts characters, not bytes. Any other built-in, and `avg`, is refused by name.

## Errors

A failure is a Redis error whose text starts with `UDB:<Code> `. The clients turn it into their error type with that code:

| Code | From |
| --- | --- |
| `Raised` | A `raise` in the routine; the message is the schema's, as written. |
| `Range` | An integer outside the exact range, or a division by zero. |
| `Invalid` | An argument of the wrong type, a value a field cannot hold, a required field left null. |
| `Conflict` | A write of a key or unique value that is taken. |
| `Constraint` | A write whose parent row is missing, or a delete a `Restrict` child stops. |
| `Busy` | A push is rebuilding the datasource's indexes; see [Push](/docs/redis/push). |
| `Configuration` | The server has no such function: the schema was never pushed there. |

## Limits

- A routine stays inside one datasource. One that names models of two is refused: `a routine runs inside one database`.
- A function blocks the server while it runs. The library sets no time limit of its own.
- A loop over rows without `chunk` is unbounded and is not refused.
- No rollback: see Atomicity above.
- No triggers, no `batch`, no `avg`, no `Float`, `Decimal`, `Date` or `Time` arithmetic.
- An action cannot read a redis model. It can only queue a `set` or a `delete`; see [Semantics](/docs/redis/semantics).
- Nothing counts, on the server, the commands a call ran or the rows it read. `udb explain` shows documented bounds only.
