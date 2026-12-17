# explain

`udb explain` shows what a routine of the schema becomes in its database: how a client calls it and in how many round trips, each statement that reaches the data, and the SQL or Lua that push loads. It reads the schema file alone: nothing is connected to and nothing is measured.

```text
udb explain [FILE] [ROUTINE] [--json]
```

A routine is a function, a procedure, a trigger or an action: anything written as `fn` in the schema. See [functions](/docs/language/functions).

## Arguments

| Argument | Meaning |
| --- | --- |
| `FILE` | The schema file. Left out, the schema of the directory is used. |
| `ROUTINE` | The name of one routine. Left out, every routine is listed, one line each. |

With one word after `explain`, the word is taken as the file when it ends in `.udb` or names an existing file, and as a routine otherwise. So `udb explain payOrder` explains `payOrder` of `schema.udb` (or `udb/schema.udb`) in the current directory.

## Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--json` | off | Print the same as JSON. |
| `-h`, `--help` | | Show the command's help. |

`--url` and `--datasource` are not used: `explain` covers every datasource of the schema and connects to none.

## Every routine

```sh
udb explain examples/store/schema.udb
```

One line per routine: its declaration, its datasource and provider, how many statements reach the data and how many of them are loops, and what a client sends to run it.

```text
function orderTotal(orderId: Int)    datasource store (postgresql)    1 statements reach the data, 0 loops    SELECT public."orderTotal"($1)
procedure restock(productId: Int, amount: Int)    datasource store (postgresql)    3 statements reach the data, 0 loops    CALL public."restock"($1, $2)
procedure payOrder(orderId: Int)    datasource store (postgresql)    11 statements reach the data, 1 loops    CALL public."payOrder"($1)
trigger touchProduct on Product    datasource store (postgresql)    0 statements reach the data, 0 loops    CREATE TRIGGER "touchProduct" BEFORE UPDATE ON "public"."products" FOR EACH ROW EXECUTE FUNCTION "public"."touchProduct"()
action signIn(customerId: Int, token: Text)    datasource store (postgresql)    5 statements reach the data, 0 loops    BEGIN; SELECT public."signIn"($1, $2); COMMIT
```

(Five of the example's lines.) A schema with no routines prints `FILE: no functions, procedures, triggers or actions`.

## One routine

```sh
udb explain examples/store/schema.udb payOrder
```

```text
procedure payOrder(orderId: Int)    datasource store (postgresql)
  call  CALL public."payOrder"($1)
  cost  1 round trip, 1 statement; all of it commits or none
  let order = one(Order where …)
      reads "orders" by its condition: PostgreSQL plans it when it runs
      the first row found, or none
  if (…)
    raise "no such order"
        fails the call and rolls its transaction back
  if (…)
    raise "only a pending order can be paid"
        fails the call and rolls its transaction back
  for (item in OrderItem where …)
      reads "order_items" by its condition: PostgreSQL plans it when it runs
      row by row: the body's statements run once per row
    let product = one(Product where …)
        reads "products" by its condition: PostgreSQL plans it when it runs
        the first row found, or none
    if (…)
      raise "not enough stock"
          fails the call and rolls its transaction back
    update Product … where …
        reads "products" by its condition: PostgreSQL plans it when it runs
        writes "products"
  update Order … where …
      reads "orders" by its condition: PostgreSQL plans it when it runs
      writes "orders"
  emitted
    | CREATE OR REPLACE PROCEDURE "public"."payOrder"("_v_orderId" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
    | DECLARE
    |   "_v_order" "public"."orders"%ROWTYPE;
    ...
    | END
    | $udb$
```

The parts:

| Part | What it says |
| --- | --- |
| first line | The routine as the schema declares it, its datasource and provider. |
| `call` | What a client sends to run it. For a trigger, the `CREATE TRIGGER` statement that makes the database run it. |
| `cost` | Round trips, and what holds together as one unit. |
| statements | Each statement that reaches the data, indented as it is nested, with how it is carried out below it. A statement inside a `for` runs once per row. |
| `emitted` | The text `udb push` loads for it: PL/pgSQL for PostgreSQL, Lua for Redis. |

### PostgreSQL

A PostgreSQL read says which table it reads and whether by a condition or every row. It does not say which index: PostgreSQL plans each statement when it runs, and `explain` does not connect. What is known from the schema is which statements run once and which once per row.

### Actions

An action that writes a Redis model shows both halves, and that they are not one transaction:

```text
action signIn(customerId: Int, token: Text)    datasource store (postgresql)
  call  BEGIN; SELECT public."signIn"($1, $2); COMMIT
  cost  1 transaction; then the drain: 1 read of the outbox, and 1 FCALL and 1 DELETE per queued write. The two are not one transaction: a write Redis refuses stays queued
  ...
  afterCommit(…)
    set SessionCache { … }
        queues one row of _udb_outbox in this transaction; version: the clock
        after the commit a drain makes it: FCALL udb_tasks_apply, one round trip, and one DELETE of the outbox row
```

See [outbox](/docs/cli/outbox).

### Redis

Redis has no planner to ask, so a Redis query is shown with the path the function library takes (the key, a unique value, or an index) and the commands that path runs, with their complexity from Redis's own documentation. This is a procedure of the repository's key-value test schema:

```text
procedure mark(customerId: Int, note: Text)    datasource cache (redis)
  call  FCALL udb_cache_fn_mark 0 <16 random bytes> <customerId> <note> <where the call before stopped>
  cost  1 round trip for every 3 rows; each call runs alone on the server, the calls together do not
  for (v in Visit where … chunk 3)
      along the index (customerId, at), equality on customerId: ZRANGEBYLEX Visit@index:customerId,at, O(log N + M) for the M entries in that range of N; then HGETALL per entry, O(fields)
      at most 3 rows a call, in the order of the index; the call answers where it stopped and the client calls again from there
      not atomic across calls: another client's writes may fall between two chunks, and a failure leaves the chunks before it made
    update Visit … where …
        by the key (id): HGETALL Visit:<key>, O(fields)
        ...
  emitted
    | F["mark"] = function(v_customerId, v_note, cursor)
    ...
```

## JSON

`--json` prints one object, `{"routines": [...]}`, on one line. With `ROUTINE` the array holds that routine; without, every routine in full. Each has:

| Field | Value |
| --- | --- |
| `name` | The routine's name. |
| `kind` | `function`, `procedure`, `trigger` or `action`. |
| `declared` | The routine as the schema declares it. |
| `datasource`, `provider` | Where it runs: the datasource's name, and `postgresql` or `redis`. |
| `call` | What a client sends. |
| `cost` | Round trips, and what holds together. |
| `steps` | An array of `{"depth", "statement", "how"}`: the statements that reach the data; `how` is an array of lines. |
| `emitted` | The SQL or Lua that push loads. |

```sh
udb explain schema.udb orderTotal --json
```

## Exit

`0` when the routines were printed. `1` when the schema is invalid or has no routine of that name (the message names the file and the routine). `2` for a usage error.

## Limits

- Nothing is measured: these are the commands a routine runs, not their times or row counts.
- A PostgreSQL statement's plan is not shown. The server's plan for a statement, running a routine to time it, and failing a pipeline on a per-row loop are not built.
- The complexity given for a Redis command is the documented one for that command, not a measurement of this data.
