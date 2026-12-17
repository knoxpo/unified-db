# explain

`udb explain` shows what a routine of the schema becomes in its database. It reads the schema file alone: nothing is connected to and nothing is measured.

## udb explain

Show what a routine becomes: its call, its statements, the text pushed.

### Synopsis

```sh
udb explain [FILE] [ROUTINE] [--json]
```

### Description

A routine is a function, a procedure, a trigger or an action: anything written as `fn` in the schema. See [functions](/docs/language/functions).

| Argument | Meaning |
| --- | --- |
| `FILE` | The schema file. Left out, the schema of the directory is used. |
| `ROUTINE` | The name of one routine. Left out, every routine is listed, one line each. |

With one word after `explain`, the word is taken as the file when it ends in `.udb` or names an existing file, and as a routine otherwise. So `udb explain payOrder` explains `payOrder` of `schema.udb` (or `udb/schema.udb`) in the current directory.

**Every routine.** One line per routine: its declaration, its datasource and provider, how many statements reach the data and how many of them are loops, and what a client sends to run it. A schema with no routines prints `FILE: no functions, procedures, triggers or actions`.

**One routine.** The parts, in order:

| Part | What it says |
| --- | --- |
| first line | The routine as the schema declares it, its datasource and provider. |
| `call` | What a client sends to run it. For a trigger, the `CREATE TRIGGER` statement that makes the database run it. |
| `cost` | Round trips, and what holds together as one unit. |
| statements | Each statement that reaches the data, indented as it is nested, with how it is carried out below it. A statement inside a `for` runs once per row. |
| `emitted` | The text `udb push` loads for it: PL/pgSQL for PostgreSQL, Lua for Redis. |

**PostgreSQL.** A read says which table it reads and whether by a condition or every row. It does not say which index: PostgreSQL plans each statement when it runs, and `explain` does not connect. What is known from the schema is which statements run once and which once per row.

**Actions.** An action that writes a Redis model shows both halves, and that they are not one transaction: the PostgreSQL transaction queues the write in `_udb_outbox`, and a drain makes it afterwards. See [outbox](/docs/cli/outbox).

**Redis.** Redis has no planner to ask, so a Redis query is shown with the path the function library takes (the key, a unique value, or an index) and the commands that path runs, with their complexity from Redis's own documentation.

**JSON.** `--json` prints one object, `{"routines": [...]}`, on one line. With `ROUTINE` the array holds that routine; without, every routine in full. Each has:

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

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--json` | | off | Print the same as JSON. |
| `-h`, `--help` | | | Show the command's help. |

`--url` and `--datasource` are accepted and not used: `explain` covers every datasource of the schema and connects to none.

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The routines were printed. |
| `1` | The schema is invalid, or has no routine of that name. |
| `2` | Usage error. |

### Examples

```sh
udb explain examples/store/schema.udb
```

```text
function objectId()    datasource store (postgresql)    0 statements reach the data, 0 loops    SELECT public."objectId"()
function orderTotal(orderId: Int)    datasource store (postgresql)    1 statements reach the data, 0 loops    SELECT public."orderTotal"($1)
procedure restock(productId: Int, amount: Int)    datasource store (postgresql)    3 statements reach the data, 0 loops    CALL public."restock"($1, $2)
procedure payOrder(orderId: Int)    datasource store (postgresql)    11 statements reach the data, 1 loops    CALL public."payOrder"($1)
trigger touchProduct on Product    datasource store (postgresql)    0 statements reach the data, 0 loops    CREATE TRIGGER "touchProduct" BEFORE UPDATE ON "public"."products" FOR EACH ROW EXECUTE FUNCTION "public"."touchProduct"()
trigger auditStock on Product    datasource store (postgresql)    1 statements reach the data, 0 loops    CREATE TRIGGER "auditStock" AFTER UPDATE ON "public"."products" FOR EACH ROW WHEN ((OLD."stock" <> NEW."stock")) EXECUTE FUNCTION "public"."auditStock"()
trigger keepOrderTotal on OrderItem    datasource store (postgresql)    1 statements reach the data, 0 loops    CREATE TRIGGER "keepOrderTotal" AFTER INSERT OR UPDATE OR DELETE ON "public"."order_items" FOR EACH ROW EXECUTE FUNCTION "public"."keepOrderTotal"()
trigger checkRating on Review    datasource store (postgresql)    2 statements reach the data, 0 loops    CREATE TRIGGER "checkRating" BEFORE INSERT OR UPDATE ON "public"."reviews" FOR EACH ROW EXECUTE FUNCTION "public"."checkRating"()
trigger promoteGold on Order    datasource store (postgresql)    3 statements reach the data, 0 loops    CREATE TRIGGER "promoteGold" AFTER UPDATE ON "public"."orders" FOR EACH ROW WHEN ((OLD."status" <> NEW."status")) EXECUTE FUNCTION "public"."promoteGold"()
action signIn(customerId: Int, token: Text)    datasource store (postgresql)    5 statements reach the data, 0 loops    BEGIN; SELECT public."signIn"($1, $2); COMMIT
action signOut(token: Text)    datasource store (postgresql)    2 statements reach the data, 0 loops    BEGIN; SELECT public."signOut"($1); COMMIT
action ordersOf(customerId: Int)    datasource store (postgresql)    1 statements reach the data, 0 loops    BEGIN; SELECT public."ordersOf"($1); COMMIT
```

One procedure (the `emitted` part is cut after its first lines here):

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
    …
```

An action that writes Redis (`emitted` cut):

```sh
udb explain examples/store/schema.udb signIn
```

```text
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
  emitted
    …
```

As JSON:

```sh
udb explain examples/store/schema.udb orderTotal --json
```

```json
{"routines":[{"call":"SELECT public.\"orderTotal\"($1)","cost":"1 round trip, 1 statement","datasource":"store","declared":"function orderTotal(orderId: Int)","emitted":"CREATE OR REPLACE FUNCTION \"public\".\"orderTotal\"(\"_v_orderId\" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$\nDECLARE\n  \"_v_total\" bigint;\nBEGIN\n  \"_v_total\" := (SELECT sum((_t1.\"qty\" * _t1.\"unit_price\")) FROM \"public\".\"order_items\" AS _t1 WHERE (_t1.\"order_id\" = \"_v_orderId\"));\n  IF (\"_v_total\" IS NULL) THEN\n    RETURN 0;\n  END IF;\n  RETURN \"_v_total\";\nEND\n$udb$","kind":"function","name":"orderTotal","provider":"postgresql","steps":[{"depth":0,"how":["sum(OrderItem where …)","  reads \"order_items\" by its condition: PostgreSQL plans it when it runs"],"statement":"let total = …"}]}]}
```

A name the schema does not have (exit 1):

```text
examples/store/schema.udb: the schema has no routine `nope`
```

### See also

- [Functions](/docs/language/functions)
- [`udb outbox`](/docs/cli/outbox), for the Redis half of an action
- [`udb push`](/docs/cli/diff-push#udb-push), which loads the `emitted` text

## Limits

- Nothing is measured: these are the commands a routine runs, not their times or row counts.
- A PostgreSQL statement's plan is not shown. The server's plan for a statement, running a routine to time it, and failing a pipeline on a per-row loop are not built.
- The complexity given for a Redis command is the documented one for that command, not a measurement of this data. The example schema has no Redis routine, so no Redis output is shown on this page.
