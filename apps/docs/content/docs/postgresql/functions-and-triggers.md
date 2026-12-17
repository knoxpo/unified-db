# Functions and triggers

Every `fn` in a schema is compiled to PL/pgSQL and created in the database by `udb push`. A function, a procedure, a trigger and an action are four ways to run the same language; `udb explain` shows the exact SQL each becomes without connecting to anything.

How to write a routine is in [Functions](/docs/language/functions). This page is what reaches PostgreSQL.

## What each kind becomes

| In the schema | In PostgreSQL | How it runs |
| --- | --- | --- |
| a `fn` that returns a value | `CREATE OR REPLACE FUNCTION "public"."name"(…) RETURNS type LANGUAGE plpgsql` | `SELECT public."name"($1)` |
| a `fn` that returns nothing, or `@procedure` | `CREATE OR REPLACE PROCEDURE "public"."name"(…) LANGUAGE plpgsql` | `CALL public."name"($1)` |
| `@trigger(before \| after, [events], on: Model, when: …)` | a function `"public"."name"()` returning `trigger`, and `CREATE TRIGGER "name" … FOR EACH ROW` | by the statement that fires it |
| `@action` | `CREATE OR REPLACE FUNCTION "public"."name"(…) RETURNS jsonb LANGUAGE plpgsql` | `BEGIN; SELECT public."name"($1); COMMIT` |

All of them live in the schema `public`, whatever the namespace of the models they use. Names keep their case, so from SQL the store's function is `"orderTotal"`; the generated clients quote it for you.

`udb explain schema.udb` lists every routine of the store example on one line each:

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

`objectId` is not in the store's files: it comes with `import { objectId } from "udb:crypto"`, and is a routine like the others. `payOrder` has no `@procedure` before it; a `fn` without a result is a procedure anyway.

## A function: `orderTotal`

```udb
fn orderTotal(orderId: Int): Int {
  let total = sum(OrderItem, { orderId: orderId }, (item) => item.qty * item.unitPrice)
  if (total == null) {
    return 0
  }
  return total
}
```

```sh
udb explain schema.udb orderTotal
```

```text
function orderTotal(orderId: Int)    datasource store (postgresql)
  call  SELECT public."orderTotal"($1)
  cost  1 round trip, 1 statement
  let total = …
      sum(OrderItem where …)
        reads "order_items" by its condition: PostgreSQL plans it when it runs
  emitted
    | CREATE OR REPLACE FUNCTION "public"."orderTotal"("_v_orderId" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
    | DECLARE
    |   "_v_total" bigint;
    | BEGIN
    |   "_v_total" := (SELECT sum((_t1."qty" * _t1."unit_price")) FROM "public"."order_items" AS _t1 WHERE (_t1."order_id" = "_v_orderId"));
    |   IF ("_v_total" IS NULL) THEN
    |     RETURN 0;
    |   END IF;
    |   RETURN "_v_total";
    | END
    | $udb$
```

Read the `emitted` block for how every routine is written:

- **Parameters and variables are `"_v_name"`**, and every column is qualified by a table alias (`_t1."qty"`). A variable can never be read as a column or the other way round, even when they share a name.
- **Fields become columns.** `item.unitPrice` is `_t1."unit_price"`, through the model's `@map`.
- **Nothing from the schema file is pasted in as SQL.** Every name goes through identifier quoting and every text value through a string literal.
- **`SET search_path = pg_catalog, pg_temp`** is on every routine, and everything else it names carries its schema. A function someone puts earlier on the caller's search path, such as an `upper(varchar)` in a schema they control, cannot take the place of a built-in inside the routine. Enum types are named `"public"."OrderStatus"` for the same reason.
- **`== null` is `IS NULL`**, and `!= null` is `IS NOT NULL`.

The lines above `emitted` are `explain`'s reading of the body: the statements that read or write rows, call a routine or raise, named by their form. `explain` does not ask PostgreSQL for a plan; a read says only that the server plans it when it runs.

## A procedure: `restock`

```udb
@procedure
fn restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise("restock amount must be positive")
  }
  update(Product, { id: productId }, (product) => { stock: product.stock + amount })
}
```

```text
procedure restock(productId: Int, amount: Int)    datasource store (postgresql)
  call  CALL public."restock"($1, $2)
  cost  1 round trip, 1 statement; all of it commits or none
  if (…)
    raise "restock amount must be positive"
        fails the call and rolls its transaction back
  update Product … where …
      reads "products" by its condition: PostgreSQL plans it when it runs
      writes "products"
  emitted
    | CREATE OR REPLACE PROCEDURE "public"."restock"("_v_productId" bigint, "_v_amount" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
    | BEGIN
    |   IF ("_v_amount" <= 0) THEN
    |     RAISE EXCEPTION USING MESSAGE = 'restock amount must be positive';
    |   END IF;
    |   UPDATE "public"."products" AS _t1 SET "stock" = (_t1."stock" + "_v_amount") WHERE (_t1."id" = "_v_productId");
    | END
    | $udb$
```

## A procedure with a loop: `payOrder`

```udb
fn payOrder(orderId: Int) {
  let order = findOne(Order, { id: orderId })
  if (order == null) {
    raise("no such order")
  }
  if (order.status != "pending") {
    raise("only a pending order can be paid")
  }
  let items = findMany(OrderItem, { orderId: orderId })
  each(items, (item) => {
    let product = findOne(Product, { id: item.productId })
    if (product.stock < item.qty) {
      raise("not enough stock")
    }
    update(Product, { id: item.productId }, (product) => { stock: product.stock - item.qty })
  })
  update(Order, { id: orderId }, { status: "paid" })
}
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
    |   "_v_item" "public"."order_items"%ROWTYPE;
    |   "_v_product" "public"."products"%ROWTYPE;
    | BEGIN
    |   SELECT _t1.* INTO "_v_order" FROM "public"."orders" AS _t1 WHERE (_t1."id" = "_v_orderId") ORDER BY _t1."id" LIMIT 1;
    |   IF ("_v_order" IS NULL) THEN
    |     RAISE EXCEPTION USING MESSAGE = 'no such order';
    |   END IF;
    |   IF ("_v_order"."status" <> 'pending') THEN
    |     RAISE EXCEPTION USING MESSAGE = 'only a pending order can be paid';
    |   END IF;
    |   FOR "_v_item" IN SELECT _t2.* FROM "public"."order_items" AS _t2 WHERE (_t2."order_id" = "_v_orderId") ORDER BY _t2."order_id", _t2."product_id" LOOP
    |     SELECT _t3.* INTO "_v_product" FROM "public"."products" AS _t3 WHERE (_t3."id" = "_v_item"."product_id") ORDER BY _t3."id" LIMIT 1;
    |     IF ("_v_product"."stock" < "_v_item"."qty") THEN
    |       RAISE EXCEPTION USING MESSAGE = 'not enough stock';
    |     END IF;
    |     UPDATE "public"."products" AS _t4 SET "stock" = (_t4."stock" - "_v_item"."qty") WHERE (_t4."id" = "_v_item"."product_id");
    |   END LOOP;
    |   UPDATE "public"."orders" AS _t5 SET "status" = 'paid' WHERE (_t5."id" = "_v_orderId");
    | END
    | $udb$
```

- **A row variable is `table%ROWTYPE`.** `findOne` is `SELECT … INTO … ORDER BY <primary key> LIMIT 1`; a row that was not found is `NULL`.
- **`findMany` followed by `each` is one `FOR … IN SELECT … LOOP`**, in primary key order, so a loop visits rows in the same order every time. The list is not held in memory first.
- **The loop runs its body once per row.** `explain` says so (`row by row`) and counts it (`1 loops`). A `batch` turns such a loop into statements over the whole set; see [Functions](/docs/language/functions).

PostgreSQL resolves a `%ROWTYPE` when the function is created, so the table must exist by then. A push creates tables before these routines. The one case it cannot order is a function used as a column default that declares rows of a table the same push creates; that is refused with a message, and pushing the table first resolves it.

## Triggers

```udb
@trigger(before, [update], on: Product)
fn touchProduct(new: Product?) {
  new.updatedAt = now()
}

@trigger(after, [update], on: Product, when: old.stock != new.stock)
fn auditStock(new: Product?, old: Product?) {
  insert(StockEvent, { productId: new.id, delta: new.stock - old.stock })
}
```

A trigger is two objects: a function that returns `trigger`, and the `CREATE TRIGGER` that `explain` shows as its `call`.

```text
trigger touchProduct on Product    datasource store (postgresql)
  call  CREATE TRIGGER "touchProduct" BEFORE UPDATE ON "public"."products" FOR EACH ROW EXECUTE FUNCTION "public"."touchProduct"()
  cost  no round trip of its own: it runs once per row inside the statement that fires it
  emitted
    | CREATE OR REPLACE FUNCTION "public"."touchProduct"() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
    | BEGIN
    |   NEW."updated_at" := now();
    |   RETURN NEW;
    | END
    | $udb$
```

```text
trigger auditStock on Product    datasource store (postgresql)
  call  CREATE TRIGGER "auditStock" AFTER UPDATE ON "public"."products" FOR EACH ROW WHEN ((OLD."stock" <> NEW."stock")) EXECUTE FUNCTION "public"."auditStock"()
  cost  no round trip of its own: it runs once per row inside the statement that fires it
  insert StockEvent { … }
      writes "stock_events"
  emitted
    | CREATE OR REPLACE FUNCTION "public"."auditStock"() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
    | BEGIN
    |   INSERT INTO "public"."stock_events" ("product_id", "delta") VALUES (NEW."id", (NEW."stock" - OLD."stock"));
    |   RETURN NULL;
    | END
    | $udb$
```

- **Every trigger is `FOR EACH ROW`.** There are no statement-level and no `INSTEAD OF` triggers.
- **`new` and `old` are PostgreSQL's `NEW` and `OLD`.** Assigning to a field of `new` in a `before` trigger changes the row that is written.
- **`when:` is the trigger's `WHEN` clause**, checked by PostgreSQL before the function is called at all.
- **What the function returns** is added for you. A `before` trigger ends with `RETURN NEW`, or `RETURN OLD` when it fires on delete; one that fires on delete and on other events returns `OLD` for a delete and `NEW` otherwise. An `after` trigger ends with `RETURN NULL`, which PostgreSQL ignores.
- **A trigger may call a function.** `keepOrderTotal` updates an order's total with `"public"."orderTotal"("_v_orderId")`, inside the statement that fired it.
- **A trigger has no call in the clients.** It runs when a row changes, whoever changes it: a client, another routine, or SQL typed by hand.

A trigger on a `@@shard` model is refused when the schema is read: Citus does not run triggers on a distributed table.

Triggers chain. In the store, `payOrder` updates a product's stock, which fires `touchProduct` and `auditStock`; it then updates the order's status, which fires `promoteGold`, which may update the customer. All of it is one `CALL`, in one transaction.

## Errors: `raise`

`raise("message")` is

```sql
RAISE EXCEPTION USING MESSAGE = 'restock amount must be positive';
```

`USING MESSAGE` takes the text as it is, so a `%` in a message is not a placeholder. The caller receives the message as written, and the clients surface PostgreSQL's error. The store prints three of them:

```text
restock 0: restock amount must be positive
pay again: only a pending order can be paid
rating 7: rating must be between 1 and 5
```

A raise rolls back everything the statement did. `payOrder` that finds too little stock for its third item leaves the first two items' stock as it was: the procedure is one statement, and PostgreSQL undoes a failed statement whole. A raise in a trigger fails the statement that fired it: the review with rating 7 is not inserted.

There is no `try` or `catch` in the language. An error always reaches the caller.

## Transactions

A routine never commits or rolls back on its own; the language has no statement for it.

- **Called on its own**, a function or procedure is one statement and so one transaction: all of it commits or none.
- **Called inside a client transaction** (`db.transaction` in TypeScript, `db.Tx` in Go) it is part of that transaction and commits or rolls back with it. The clients open transactions at `REPEATABLE READ`.
- **Called inside `as`**, it runs as the role of that request. Routines are not `SECURITY DEFINER`: every statement in them is held to the caller's privileges and row-level security. See [Access rules](/docs/postgresql/access-rules).
- **A trigger** is part of the statement that fired it.

## Actions

An action is a function that a client runs in a transaction of its own: `BEGIN; SELECT public."name"(…); COMMIT`. It returns `jsonb`, an object whose `result` holds values as text, which the client reads back as the schema's types.

```text
action ordersOf(customerId: Int)    datasource store (postgresql)
  call  BEGIN; SELECT public."ordersOf"($1); COMMIT
  cost  1 transaction; it queues nothing for redis
  return all(Order where …)
      reads "orders" by its condition: PostgreSQL plans it when it runs
  emitted
    | CREATE OR REPLACE FUNCTION "public"."ordersOf"("_v_customerId" bigint) RETURNS jsonb LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp SET TimeZone = 'UTC' SET DateStyle = 'ISO' SET IntervalStyle = 'iso_8601' SET bytea_output = 'hex' SET extra_float_digits = 1 AS $udb$
    | DECLARE
    |   _udb_n bigint := 0;
    |   _udb_raw text[];
    | BEGIN
    |   RETURN jsonb_build_object('result', (SELECT COALESCE(jsonb_agg(jsonb_build_array(_t1."id"::text, _t1."customer_id"::text, _t1."status"::text, _t1."total"::text, _t1."ref"::text, _t1."placed_at"::text) ORDER BY _t1."id"), '[]'::jsonb) FROM "public"."orders" AS _t1 WHERE (_t1."customer_id" = "_v_customerId")));
    | END
    | $udb$
```

An action's function also pins `TimeZone`, `DateStyle`, `IntervalStyle`, `bytea_output` and `extra_float_digits`, so the text it returns reads the same whatever the caller's session has set.

An action may write a Redis model. PostgreSQL cannot write to Redis, so the action queues the write as a row of `public._udb_outbox`, in its own transaction, and the write is made after the commit. `udb explain` says so for the store's `signIn`:

```text
  afterCommit(…)
    set SessionCache { … }
        queues one row of _udb_outbox in this transaction; version: the clock
        after the commit a drain makes it: FCALL udb_tasks_apply, one round trip, and one DELETE of the outbox row
```

The PostgreSQL commit and the Redis write are not one transaction: a write Redis refuses stays queued. The outbox table is pushed with a schema whose actions write Redis, like any table. What happens to the queue is in [Outbox](/docs/language/outbox).

## How a push changes routines

`udb` manages a function or a trigger only when its comment starts with `udb:`. The comment records two hashes: one of the signature (kind, parameter types, result) and one of the whole definition. Functions and triggers without the marker, an extension's or one made by hand, are never read, changed or dropped.

| Change in the schema | What the push runs |
| --- | --- |
| the body | `CREATE OR REPLACE`, in place, and a new comment; its triggers are left alone |
| parameters, result, or function to procedure | `DROP` the old one first, then create: `CREATE OR REPLACE` cannot change those, and would add an overload |
| a trigger's timing, events or `when` | `DROP TRIGGER`, then `CREATE TRIGGER` |
| a trigger removed | the trigger and its function are dropped |
| a function or procedure removed | a note; `--prune` drops it |

None of this counts as data loss. `--accept-data-loss` covers stored data and cannot see what a routine does when it runs.

A function that a column default calls is created before the tables. Every other function is created after the tables and before the triggers that use it.

## Extensions a routine can need

A routine that calls `randomBytes` needs pgcrypto. The push runs `CREATE EXTENSION IF NOT EXISTS "pgcrypto" WITH SCHEMA "public"` and the routine calls `public.gen_random_bytes`. The store's `objectId()` does:

```text
    |   RETURN concat(lpad(to_hex(floor(extract(epoch FROM now()))::bigint), (8)::int, '0'), encode(public.gen_random_bytes((8)::int), 'hex'));
```

## Limits

- A routine cannot use a `@@tenant` model: it lives in `public` and names one table per model.
- A routine uses models of one datasource. An action is the exception, and only to queue Redis writes.
- `chunk` loops are for Redis. In PostgreSQL a loop runs inside one transaction, and the schema is refused: use `batch`.
- A routine name longer than 63 bytes is refused.
- PL/pgSQL does not record what a function calls. Dropping a function another one calls succeeds, and the caller fails when it runs. The schema checker refuses a call to a routine the schema does not declare, which covers routines kept in the schema.
- PostgreSQL checks little more than the syntax of a PL/pgSQL body when it creates the function; the rest is checked when it runs. `udb validate` type-checks the routine in the schema language; what only the server can know, such as a missing extension function, shows at the first call.
- `udb explain` reads the file alone. It does not show the server's plan of any statement and measures nothing.
