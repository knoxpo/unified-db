# Functions reference

Every call, statement and routine attribute of the schema language, one entry each: what it does, its signature, its parameters, what it returns, where it runs, and an example with what the example becomes. For the language as a whole, read [Functions](/docs/language/functions) first.

## How to read an entry

- **Signature** uses `Model` for a model name, `rows` for [which rows](#which-rows), and `(row) => …` for a lambda.
- **Backends** says whether a PostgreSQL routine, a Redis routine, or both take it. A call a backend cannot run exactly is refused where the schema is read, with the line and column.
- Under each example, the tabs show its real output, from `udb explain` and `udb generate` run on the reference schemas in `apps/docs/content/examples/`:
  - **PostgreSQL**: the PL/pgSQL `udb push` loads.
  - **Redis**: the Lua `udb push` loads into the datasource's function library.
  - **TypeScript**, **Go**: the function the generated client exports for the routine. A Go client reads one PostgreSQL datasource, so a Redis routine has no Go tab.

The examples use these models:

```udb
model Product in shop {
  id        Int        @id
  name      Text
  stock     Int
  price     Int
  updatedAt Timestamp?
}

model Order in shop {
  id     Int    @id
  status Status
  total  Int?
}

model OrderItem in shop {
  id        Int @id
  orderId   Int
  productId Int
  qty       Int
  unitPrice Int
}

model StockEvent in shop {
  id        Int @id
  productId Int
  delta     Int
}
```

and one Redis model, with indexes on the fields its routines query:

```udb
model Session in cache {
  token      Text @id
  customerId Int
  tier       Text

  @@index([customerId])
  @@index([tier])
}
```

## Which rows

`findOne`, `findMany`, `update`, `delete` and every query take a `rows` argument in one of two forms:

| Form | Means | Example |
| --- | --- | --- |
| a record | equality on every field named | `{ orderId: orderId }` |
| a lambda of the row | the rows where it gives `true` | `(item) => item.qty >= 10` |

- A record's values are variables and expressions, never the model's own fields. `{}` is refused: leave the argument out to mean every row.
- A lambda must use a field of its row, so it cannot match every row by mistake.

---

## Routine attributes

A routine is `fn name(params): Result { … }`. One with a result is a function; one without is a procedure. An attribute before `fn` says what else runs it.

### `fn`

Declares a function (with a result) or a procedure (without).

```text
fn name(param: Type, …): Type { … }
fn name(param: Type, …) { … }
```

| Part | Notes |
| --- | --- |
| `name` | unique among routines; not a keyword, built-in or form |
| `param: Type` | `Bool`, `Int`, `Float`, `Decimal(p, s)`, `Text`, `Varchar(n)`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval`, `Json`, `Bytes`, or an enum |
| `: Type` | the result. Every path of a function ends in `return` or `raise` |

**Backends** PostgreSQL: a `FUNCTION` or `PROCEDURE`. Redis: a function of the library `udb_DATASOURCE`, when all its models are in one Redis datasource.
**Called by** other routines, `@default(name())`, access rules, and the generated clients.

```udb
fn triangle(n: Int): Int {
  let total = 0
  for (i in 0..n) {
    total = total + i
  }
  return total
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."triangle"("_v_n" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
DECLARE
  "_v_total" bigint;
  "_v_i" bigint;
BEGIN
  "_v_total" := 0;
  FOR "_v_i" IN 0..("_v_n") - 1 LOOP
    "_v_total" := ("_v_total" + "_v_i");
  END LOOP;
  RETURN "_v_total";
END
$udb$
```

::tab Redis

```lua
F["triangle"] = function(v_n)
local v_total = 0
for v_i = 0, (v_n) - 1 do
v_total = num("+", v_total, v_i)
end
do return v_total end
end
routine("triangle", {"Int"}, "Int", F["triangle"])
```

::tab TypeScript

```ts
export async function triangle(db: UnifiedDb, args: { n: rt.IntInput }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) Triangle(ctx context.Context, n int64) (*int64, error)
```

::end-tabs

`triangle` names no model, so with two datasources it goes to both: one routine, two outputs.

### `@procedure`

Says outright that a routine changes data and returns nothing. A `fn` without a result is a procedure already; with `@procedure` a result type is refused.

```text
@procedure
fn name(param: Type, …) { … }
```

**Backends** PostgreSQL (`CREATE PROCEDURE`, called with `CALL`), Redis.

```udb
@procedure
fn restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise("restock amount must be positive")
  }
  update(Product, { id: productId }, (product) => { stock: product.stock + amount })
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE PROCEDURE "public"."restock"("_v_productId" bigint, "_v_amount" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  IF ("_v_amount" <= 0) THEN
    RAISE EXCEPTION USING MESSAGE = 'restock amount must be positive';
  END IF;
  UPDATE "public"."Product" AS _t1 SET "stock" = (_t1."stock" + "_v_amount") WHERE (_t1."id" = "_v_productId");
END
$udb$
```

::tab TypeScript

```ts
export async function restock(db: UnifiedDb, args: { productId: rt.IntInput; amount: rt.IntInput }): Promise<void>;
```

::tab Go

```go
func (d *DB) Restock(ctx context.Context, productId int64, amount int64) error
```

::end-tabs

### `@trigger`

Runs a routine in the database once for every row an `insert`, `update` or `delete` changes.

```text
@trigger(timing, [events], on: Model, when: condition)
fn name(new: Model?, old: Model?) { … }
```

| Parameter | Values | Notes |
| --- | --- | --- |
| `timing` | `before`, `after` | a `before` trigger may change `new` |
| `events` | `insert`, `update`, `delete` | each at most once, at least one |
| `on:` | a model | |
| `when:` | a `Bool` over `old` and `new` | optional, last. Cannot query a model |
| `new`, `old` | `Model?` | either, both or none. No `new` on a delete-only trigger, no `old` on an insert-only one |

**Returns** nothing. **Backends** PostgreSQL only: a function returning `trigger` and `CREATE TRIGGER … FOR EACH ROW`. Refused on a Redis model (a write by any other Redis client would bypass it) and on a `@@shard` model. A client never calls a trigger.

```udb
@trigger(before, [update], on: Product)
fn touchProduct(new: Product?) {
  new.updatedAt = now()
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."touchProduct"() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  NEW."updatedAt" := now();
  RETURN NEW;
END
$udb$
```

::end-tabs

With `when:`:

```udb
@trigger(after, [update], on: Product, when: old.stock != new.stock)
fn auditStock(new: Product?, old: Product?) {
  insert(StockEvent, { id: epochSeconds(), productId: new.id, delta: new.stock - old.stock })
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."auditStock"() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  INSERT INTO "public"."StockEvent" ("id", "productId", "delta") VALUES (floor(extract(epoch FROM now()))::bigint, NEW."id", (NEW."stock" - OLD."stock"));
  RETURN NULL;
END
$udb$
```

::end-tabs

### `@action`

A routine a client runs by name, in one PostgreSQL transaction. It is the one routine that may also write a Redis model, through [`afterCommit`](#aftercommit).

```text
@action
@action(in: datasource)
fn name(param: Type, …): Type | Model | Model[] { … }
```

| Part | Notes |
| --- | --- |
| `in:` | the PostgreSQL datasource it runs in; needed when no model it reads says |
| result | a value, a row (`: Model`), or rows (`: Model[]`, returned as `return findMany(…)`) |

**Backends** PostgreSQL: a function returning `jsonb`, called in `BEGIN … COMMIT`. A Redis write is queued in the outbox and made after the commit ([Outbox](/docs/language/outbox)). **Called by** clients only; no routine can call an action.

```udb
@action
fn signIn(customerId: Int, token: Text): Order[] {
  afterCommit(() => set(Session, { token: token, customerId: customerId, tier: "member" }))
  return findMany(Order, (order) => order.status == "pending" && order.id > customerId)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."signIn"("_v_customerId" bigint, "_v_token" text) RETURNS jsonb LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp SET TimeZone = 'UTC' SET DateStyle = 'ISO' SET IntervalStyle = 'iso_8601' SET bytea_output = 'hex' SET extra_float_digits = 1 AS $udb$
DECLARE
  _udb_n bigint := 0;
  _udb_raw text[];
BEGIN
  _udb_raw := ARRAY[(("_v_token")::text)::text, (("_v_customerId")::bigint)::text, (('member')::text)::text]::text[];
  IF _udb_raw[1] IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'Session.token: a key is not null'; END IF;
  IF _udb_raw[2] IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'Session.customerId is required'; END IF;
  IF _udb_raw[3] IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'Session.tier is required'; END IF;
  _udb_n := _udb_n + 1;
  INSERT INTO "public"."_udb_outbox" ("id", "v", "op", "attempts", "at") VALUES (gen_random_uuid(), (extract(epoch FROM clock_timestamp()) * 1000000)::bigint * 1000 + _udb_n, jsonb_build_object('source', 'cache', 'model', 'Session', 'k', CASE WHEN _udb_raw[1] IS NULL THEN '"Null"' ELSE '{"Text":' || to_json(_udb_raw[1])::text || '}' END, 'f', jsonb_build_array('token', 'customerId', 'tier'), 'set', jsonb_build_array(CASE WHEN _udb_raw[1] IS NULL THEN '"Null"' ELSE '{"Text":' || to_json(_udb_raw[1])::text || '}' END, CASE WHEN _udb_raw[2] IS NULL THEN '"Null"' ELSE '{"Int":' || _udb_raw[2] || '}' END, CASE WHEN _udb_raw[3] IS NULL THEN '"Null"' ELSE '{"Text":' || to_json(_udb_raw[3])::text || '}' END)), 0, clock_timestamp());
  RETURN jsonb_build_object('result', (SELECT COALESCE(jsonb_agg(jsonb_build_array(_t1."id"::text, _t1."status"::text, _t1."total"::text) ORDER BY _t1."id"), '[]'::jsonb) FROM "public"."Order" AS _t1 WHERE ((_t1."status" = 'pending') AND (_t1."id" > "_v_customerId"))));
END
$udb$
```

::tab TypeScript

```ts
export async function signIn(db: UnifiedDb, args: { customerId: rt.IntInput; token: string }): Promise<Order[]>;
```

::tab Go

```go
func (d *DB) SignIn(ctx context.Context, redis Redis, customerId int64, token string) ([]Order, error)
```

::end-tabs

---

## Statements

### `let`

Declares a variable. The type is the value's, or the one written.

```text
let name = value
let name: Type = value
let row = findOne(Model, rows)
let rows = findMany(Model, rows)
```

- A name is declared once per routine, whatever block it is in, and must be used.
- `let x: Type = null` needs the type: `null` alone has none.
- A variable from `let` is assigned with `x = value`. Parameters and rows cannot be assigned.

Example: [`for`](#for), [`sum`](#sum).

### `if`

```text
if (condition) { … } else if (condition) { … } else { … }
```

The condition is a `Bool` in parentheses. Compiles to `IF … THEN … ELSIF … ELSE … END IF` on PostgreSQL and `if … elseif … else … end` on Redis. Example: [`raise`](#raise).

### `for`

Counts an `Int` from `from` up to, not including, `to`. For loops over rows, use [`each`](#each).

```text
for (i in from..to) { … }
```

**Backends** PostgreSQL, Redis. Example and output: [`fn`](#fn).

### `return`

Ends the routine. `return value` in a function, bare `return` in a procedure or trigger. An action returns a value, a row variable, or `findMany(…)`.

Example and output: [`sum`](#sum).

### `raise`

Stops the call with an error. The caller receives the message as written, and the call's transaction rolls back.

```text
raise("message")
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `message` | a quoted string | not an expression |

**Backends** PostgreSQL: `RAISE EXCEPTION`. Redis: allowed only before the routine's first write, since Redis cannot undo a write:

```text
schema.udb:routine `drop`: this `raise` can fail after a write was made, and Redis does not undo a write; move the checks before the first write
```

Example and output: [`@procedure`](#procedure).

### Assignment

```text
name = value         // a variable declared with let
new.field = value    // in a before trigger on insert or update
```

Example and output: [`@trigger`](#trigger).

---

## Reading rows

### `findOne`

The first row that matches, in primary key order, or a row that equals `null`.

```text
let row = findOne(Model, rows)
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `Model` | a model | |
| `rows` | [which rows](#which-rows) | |

**Returns** a row variable: read its fields as `row.field`, compare it only with `null`. Only in a `let`.
**Backends** PostgreSQL, Redis (when a key, unique value or index answers it).

Example and output: [`each`](#each).

### `findMany`

Names the rows that match, in primary key order, for [`each`](#each), [`chunk`](#chunk), [`batch`](#batch) or an action's `return`.

```text
let rows = findMany(Model)
let rows = findMany(Model, rows)
```

**Returns** a row set. It is read where it is used, so nothing may write between the `let` and the loop, and it is not a value: it cannot be compared, passed or assigned.
**Backends** PostgreSQL, Redis.

### `each`

Runs the body once per row, in primary key order, inside the database. Each run sees what the runs before it wrote.

```text
each(rows, (row) => { statements })
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `rows` | a `findMany` variable or call | |
| `(row) => { … }` | a lambda | `row` is read-only |

**Backends** PostgreSQL: a `FOR … IN SELECT … LOOP`. Redis: a loop over the index scan.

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
    update(Product, { id: item.productId }, (product) => { stock: product.stock - item.qty })
  })
  update(Order, { id: orderId }, { status: "paid" })
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE PROCEDURE "public"."payOrder"("_v_orderId" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
DECLARE
  "_v_order" "public"."Order"%ROWTYPE;
  "_v_item" "public"."OrderItem"%ROWTYPE;
BEGIN
  SELECT _t1.* INTO "_v_order" FROM "public"."Order" AS _t1 WHERE (_t1."id" = "_v_orderId") ORDER BY _t1."id" LIMIT 1;
  IF ("_v_order" IS NULL) THEN
    RAISE EXCEPTION USING MESSAGE = 'no such order';
  END IF;
  IF ("_v_order"."status" <> 'pending') THEN
    RAISE EXCEPTION USING MESSAGE = 'only a pending order can be paid';
  END IF;
  FOR "_v_item" IN SELECT _t2.* FROM "public"."OrderItem" AS _t2 WHERE (_t2."orderId" = "_v_orderId") ORDER BY _t2."id" LOOP
    UPDATE "public"."Product" AS _t3 SET "stock" = (_t3."stock" - "_v_item"."qty") WHERE (_t3."id" = "_v_item"."productId");
  END LOOP;
  UPDATE "public"."Order" AS _t4 SET "status" = 'paid' WHERE (_t4."id" = "_v_orderId");
END
$udb$
```

::tab TypeScript

```ts
export async function payOrder(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<void>;
```

::tab Go

```go
func (d *DB) PayOrder(ctx context.Context, orderId int64) error
```

::end-tabs

### `batch`

A loop that must run as set-based statements: one statement per write for all rows, not one per row. Use it for large loops on PostgreSQL.

```text
batch(datasource, rows, (row) => { statements })
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `datasource` | a PostgreSQL datasource | every model in the body belongs to it |
| `rows` | a `findMany` | |
| body | reads (`findOne` by key), then checks (`if (…) { raise(…) }`), then one write per model | |

**Backends** PostgreSQL only. It is accepted only when the schema's keys prove that no row's run reads or rewrites what another row's run wrote; otherwise it is refused with the reason:

```text
schema.udb:13:3: this `batch` cannot run as set-based statements: `update(OrderItem, …)` writes `OrderItem`, the model the `batch` loops over; use `each` to run it row by row
```

```udb
fn logShipment(orderId: Int) {
  batch(shop, findMany(OrderItem, { orderId: orderId }), (item) => {
    insert(StockEvent, { id: item.id, productId: item.productId, delta: -item.qty })
  })
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE PROCEDURE "public"."logShipment"("_v_orderId" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  INSERT INTO "public"."StockEvent" ("id", "productId", "delta") SELECT _t1."id", _t1."productId", (-_t1."qty") FROM "public"."OrderItem" AS _t1 WHERE (_t1."orderId" = "_v_orderId") ORDER BY _t1."id";
END
$udb$
```

::tab TypeScript

```ts
export async function logShipment(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<void>;
```

::tab Go

```go
func (d *DB) LogShipment(ctx context.Context, orderId int64) error
```

::end-tabs

### `chunk`

A loop over the rows of a Redis model, at most `n` rows per call. Each call runs alone on the server and returns where it stopped; the generated client calls again from there until the rows are done. Not atomic across calls.

```text
chunk(n, rows, (row) => { statements })
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `n` | an `Int` literal | rows per call |
| `rows` | a `findMany` of a Redis model | read in the order of the index that answers it |

**Backends** Redis only, and it is the whole body of its procedure. On PostgreSQL use [`batch`](#batch) or [`each`](#each). More in [Paging](/docs/language/paging#chunk).

```udb
fn endTrials() {
  chunk(500, findMany(Session, { tier: "trial" }), (session) => {
    delete(Session, { token: session.token })
  })
}
```

::tabs output

::tab Redis

```lua
F["endTrials"] = function(cursor)
local hits, last = scan(M["Session"], {{"tier", "==", encv("Text", "trial") or NULL}}, {take = 500, after = cursor, })
for _, hit in ipairs(hits) do
local v_session = hit[2]
for _, hit in ipairs(scan(M["Session"], {{"token", "==", encv("Text", fld(v_session, "token")) or NULL}}, {})) do delete(M["Session"], hit[1], hit[2]) end
end
do return last end
end
routine("endTrials", {}, nil, F["endTrials"], true)
```

::tab TypeScript

```ts
export async function endTrials(db: UnifiedDb): Promise<void>;
```

::end-tabs

---

## Writing rows

### `insert`

Inserts one row.

```text
insert(Model, { field: value, … })
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `Model` | a model | |
| values | a record | every required field without a default |

**Backends** PostgreSQL, Redis. In an action, a Redis model is written with [`set`](#set) instead.

```udb
fn recordStock(id: Int, productId: Int, delta: Int) {
  insert(StockEvent, { id: id, productId: productId, delta: delta })
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE PROCEDURE "public"."recordStock"("_v_id" bigint, "_v_productId" bigint, "_v_delta" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  INSERT INTO "public"."StockEvent" ("id", "productId", "delta") VALUES ("_v_id", "_v_productId", "_v_delta");
END
$udb$
```

::tab TypeScript

```ts
export async function recordStock(db: UnifiedDb, args: { id: rt.IntInput; productId: rt.IntInput; delta: rt.IntInput }): Promise<void>;
```

::tab Go

```go
func (d *DB) RecordStock(ctx context.Context, id int64, productId int64, delta int64) error
```

::end-tabs

### `update`

Updates the rows that match.

```text
update(Model, rows, { field: value, … })
update(Model, rows, (row) => { field: value, … })
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `Model` | a model | |
| `rows` | [which rows](#which-rows) | |
| values | a record, or a lambda of the row being updated | at least one field |

**Backends** PostgreSQL, Redis. Example and output: [`@procedure`](#procedure) (a lambda of the row) and [`each`](#each) (a record).

### `delete`

Deletes the rows that match.

```text
delete(Model, rows)
```

**Backends** PostgreSQL, Redis. In an action, a Redis row is deleted inside [`afterCommit`](#aftercommit).

```udb
fn clearOrder(orderId: Int) {
  delete(OrderItem, { orderId: orderId })
  delete(Order, (order) => order.id == orderId && order.status != "paid")
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE PROCEDURE "public"."clearOrder"("_v_orderId" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  DELETE FROM "public"."OrderItem" AS _t1 WHERE (_t1."orderId" = "_v_orderId");
  DELETE FROM "public"."Order" AS _t2 WHERE ((_t2."id" = "_v_orderId") AND (_t2."status" <> 'paid'));
END
$udb$
```

::tab TypeScript

```ts
export async function clearOrder(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<void>;
```

::tab Go

```go
func (d *DB) ClearOrder(ctx context.Context, orderId int64) error
```

::end-tabs

### `afterCommit`

In an action: Redis writes made after the PostgreSQL transaction commits. The values are taken inside the transaction; the write is queued in the outbox and made after the commit.

```text
afterCommit(() => statement)
afterCommit(() => { statements })
```

It holds only [`set`](#set) and `delete` of Redis models, and those are refused outside it. **Backends** PostgreSQL actions only. Example and output: [`@action`](#action). A delete:

```udb
@action(in: shop)
fn signOut(token: Text) {
  afterCommit(() => delete(Session, { token: token }))
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."signOut"("_v_token" text) RETURNS jsonb LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp SET TimeZone = 'UTC' SET DateStyle = 'ISO' SET IntervalStyle = 'iso_8601' SET bytea_output = 'hex' SET extra_float_digits = 1 AS $udb$
DECLARE
  _udb_n bigint := 0;
  _udb_raw text[];
BEGIN
  _udb_raw := ARRAY[(("_v_token")::text)::text]::text[];
  IF _udb_raw[1] IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'Session.token: a key is not null'; END IF;
  _udb_n := _udb_n + 1;
  INSERT INTO "public"."_udb_outbox" ("id", "v", "op", "attempts", "at") VALUES (gen_random_uuid(), (extract(epoch FROM clock_timestamp()) * 1000000)::bigint * 1000 + _udb_n, jsonb_build_object('source', 'cache', 'model', 'Session', 'k', CASE WHEN _udb_raw[1] IS NULL THEN '"Null"' ELSE '{"Text":' || to_json(_udb_raw[1])::text || '}' END, 'del', jsonb_build_array(CASE WHEN _udb_raw[1] IS NULL THEN '"Null"' ELSE '{"Text":' || to_json(_udb_raw[1])::text || '}' END)), 0, clock_timestamp());
  RETURN '{}'::jsonb;
END
$udb$
```

::tab TypeScript

```ts
export async function signOut(db: UnifiedDb, args: { token: string }): Promise<void>;
```

::tab Go

```go
func (d *DB) SignOut(ctx context.Context, redis Redis, token string) error
```

::end-tabs

### `set`

In an action, inside `afterCommit`: writes the whole row of a Redis model. A field left out is `null`.

```text
afterCommit(() => set(RedisModel, { field: value, … }))
```

Example and output: [`@action`](#action).

---

## Queries

A query reads a model and gives one value. On Redis a query must be answered by a key, a unique value or an `@@index`: a Redis routine never walks every row, and the error names the index that would answer it:

```text
schema.udb:routine `sessionsOf`: `Session.customerId` has no index on datasource `cache` (redis); add `@@index([customerId])` or query by `token`
```

### `count`

How many rows match.

```text
count(Model): Int
count(Model, rows): Int
```

**Backends** PostgreSQL, Redis.

```udb
fn lineCount(orderId: Int): Int {
  return count(OrderItem, { orderId: orderId })
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."lineCount"("_v_orderId" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN (SELECT count(*) FROM "public"."OrderItem" AS _t1 WHERE (_t1."orderId" = "_v_orderId"));
END
$udb$
```

::tab TypeScript

```ts
export async function lineCount(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) LineCount(ctx context.Context, orderId int64) (*int64, error)
```

::end-tabs

On Redis, over an indexed field:

```udb
fn sessionsOf(customerId: Int): Int {
  return count(Session, { customerId: customerId })
}
```

::tabs output

::tab Redis

```lua
F["sessionsOf"] = function(v_customerId)
do return #scan(M["Session"], {{"customerId", "==", encv("Int", v_customerId) or NULL}}, {}) end
end
routine("sessionsOf", {"Int"}, "Int", F["sessionsOf"])
```

::tab TypeScript

```ts
export async function sessionsOf(db: UnifiedDb, args: { customerId: rt.IntInput }): Promise<bigint | null>;
```

::end-tabs

### `exists`

Whether any row matches.

```text
exists(Model): Bool
exists(Model, rows): Bool
```

**Backends** PostgreSQL, Redis.

```udb
fn hasBulkLine(orderId: Int): Bool {
  return exists(OrderItem, (item) => item.orderId == orderId && item.qty >= 10)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."hasBulkLine"("_v_orderId" bigint) RETURNS boolean LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN (EXISTS (SELECT 1 FROM "public"."OrderItem" AS _t1 WHERE ((_t1."orderId" = "_v_orderId") AND (_t1."qty" >= 10))));
END
$udb$
```

::tab TypeScript

```ts
export async function hasBulkLine(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<boolean | null>;
```

::tab Go

```go
func (d *DB) HasBulkLine(ctx context.Context, orderId int64) (*bool, error)
```

::end-tabs

### `sum`

The sum of a value over the rows that match.

```text
sum(Model, (row) => value)
sum(Model, rows, (row) => value)
```

| Parameter | Type | Notes |
| --- | --- | --- |
| `rows` | [which rows](#which-rows) | optional |
| `(row) => value` | a number | must use a field of the row |

**Returns** the value's number type, or `null` over no rows. **Backends** PostgreSQL, Redis.

```udb
fn orderTotal(orderId: Int): Int {
  let total = sum(OrderItem, { orderId: orderId }, (item) => item.qty * item.unitPrice)
  if (total == null) {
    return 0
  }
  return total
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."orderTotal"("_v_orderId" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
DECLARE
  "_v_total" bigint;
BEGIN
  "_v_total" := (SELECT sum((_t1."qty" * _t1."unitPrice")) FROM "public"."OrderItem" AS _t1 WHERE (_t1."orderId" = "_v_orderId"));
  IF ("_v_total" IS NULL) THEN
    RETURN 0;
  END IF;
  RETURN "_v_total";
END
$udb$
```

::tab TypeScript

```ts
export async function orderTotal(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) OrderTotal(ctx context.Context, orderId int64) (*int64, error)
```

::end-tabs

### `avg`

The average of a value over the rows that match.

```text
avg(Model, (row) => value)
avg(Model, rows, (row) => value)
```

**Returns** `Float` for an `Int` value, otherwise the value's type; `null` over no rows. **Backends** PostgreSQL only: refused on Redis, where the result would depend on the server.

```udb
fn meanQty(orderId: Int): Float {
  return avg(OrderItem, { orderId: orderId }, (item) => item.qty)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."meanQty"("_v_orderId" bigint) RETURNS double precision LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN (SELECT avg(_t1."qty") FROM "public"."OrderItem" AS _t1 WHERE (_t1."orderId" = "_v_orderId"));
END
$udb$
```

::tab TypeScript

```ts
export async function meanQty(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<number | null>;
```

::tab Go

```go
func (d *DB) MeanQty(ctx context.Context, orderId int64) (*float64, error)
```

::end-tabs

### `min`

The smallest value over the rows that match.

```text
min(Model, (row) => value)
min(Model, rows, (row) => value)
```

**Returns** the value's type, or `null` over no rows. Not over `Bool` or a row. **Backends** PostgreSQL, Redis.

```udb
fn cheapest(orderId: Int): Int {
  return min(OrderItem, { orderId: orderId }, (item) => item.unitPrice)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."cheapest"("_v_orderId" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN (SELECT min(_t1."unitPrice") FROM "public"."OrderItem" AS _t1 WHERE (_t1."orderId" = "_v_orderId"));
END
$udb$
```

::tab TypeScript

```ts
export async function cheapest(db: UnifiedDb, args: { orderId: rt.IntInput }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) Cheapest(ctx context.Context, orderId int64) (*int64, error)
```

::end-tabs

### `max`

The largest value over the rows that match. `rows` left out means every row.

```text
max(Model, (row) => value)
max(Model, rows, (row) => value)
```

**Returns** the value's type, or `null` over no rows. Not over `Bool` or a row. **Backends** PostgreSQL, Redis.

```udb
fn dearest(): Int {
  return max(OrderItem, (item) => item.unitPrice)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."dearest"() RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN (SELECT max(_t1."unitPrice") FROM "public"."OrderItem" AS _t1);
END
$udb$
```

::tab TypeScript

```ts
export async function dearest(db: UnifiedDb): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) Dearest(ctx context.Context) (*int64, error)
```

::end-tabs

---

## Built-in calls

An argument may be `null` wherever a type is named. The examples are in `builtins.udb`; a Redis tab appears where a Redis routine takes the call.

### `now`

The current time: the start of the transaction on PostgreSQL.

```text
now(): Timestamp
```

**Backends** PostgreSQL, Redis. Also a field default: `@default(now())`, set by the client on create.

```udb
fn stamp(): Timestamp {
  return now()
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."stamp"() RETURNS timestamp with time zone LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN now();
END
$udb$
```

::tab Redis

```lua
F["stamp"] = function()
do return micros() end
end
routine("stamp", {}, "Timestamp", F["stamp"])
```

::tab TypeScript

```ts
export async function stamp(db: UnifiedDb): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) Stamp(ctx context.Context) (*time.Time, error)
```

::end-tabs

### `coalesce`

The first argument that is not `null`.

```text
coalesce(a, b, …): T
```

Two or more arguments, all of one type. **Backends** PostgreSQL, Redis.

```udb
fn orZero(n: Int): Int {
  return coalesce(n, 0)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."orZero"("_v_n" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN coalesce("_v_n", 0);
END
$udb$
```

::tab Redis

```lua
F["orZero"] = function(v_n)
do return coalesce(v_n, 0) end
end
routine("orZero", {"Int"}, "Int", F["orZero"])
```

::tab TypeScript

```ts
export async function orZero(db: UnifiedDb, args: { n: rt.IntInput }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) OrZero(ctx context.Context, n int64) (*int64, error)
```

::end-tabs

### `length`

The number of characters of a text.

```text
length(text: Text): Int
```

**Backends** PostgreSQL, Redis.

```udb
fn nameLength(name: Text): Int {
  return length(name)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."nameLength"("_v_name" text) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN length("_v_name");
END
$udb$
```

::tab Redis

```lua
F["nameLength"] = function(v_name)
do return length(v_name) end
end
routine("nameLength", {"Text"}, "Int", F["nameLength"])
```

::tab TypeScript

```ts
export async function nameLength(db: UnifiedDb, args: { name: string }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) NameLength(ctx context.Context, name string) (*int64, error)
```

::end-tabs

### `lower`

The text in lower case.

```text
lower(text: Text): Text
```

**Backends** PostgreSQL only: on Redis the result would depend on the server.

```text
schema.udb: routine `slug`: `lower` is not supported in a redis routine
```

```udb
fn slug(name: Text): Text {
  return lower(name)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."slug"("_v_name" text) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN lower("_v_name");
END
$udb$
```

::tab TypeScript

```ts
export async function slug(db: UnifiedDb, args: { name: string }): Promise<string | null>;
```

::tab Go

```go
func (d *DB) Slug(ctx context.Context, name string) (*string, error)
```

::end-tabs

### `upper`

The text in upper case.

```text
upper(text: Text): Text
```

**Backends** PostgreSQL only.

```udb
fn shout(text: Text): Text {
  return upper(text)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."shout"("_v_text" text) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN upper("_v_text");
END
$udb$
```

::tab TypeScript

```ts
export async function shout(db: UnifiedDb, args: { text: string }): Promise<string | null>;
```

::tab Go

```go
func (d *DB) Shout(ctx context.Context, text string) (*string, error)
```

::end-tabs

### `abs`

The absolute value.

```text
abs(number: Int | Float | Decimal): same type
```

**Backends** PostgreSQL, Redis.

```udb
fn distance(a: Int, b: Int): Int {
  return abs(a - b)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."distance"("_v_a" bigint, "_v_b" bigint) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN abs(("_v_a" - "_v_b"));
END
$udb$
```

::tab Redis

```lua
F["distance"] = function(v_a, v_b)
do return abs(num("-", v_a, v_b)) end
end
routine("distance", {"Int", "Int"}, "Int", F["distance"])
```

::tab TypeScript

```ts
export async function distance(db: UnifiedDb, args: { a: rt.IntInput; b: rt.IntInput }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) Distance(ctx context.Context, a int64, b int64) (*int64, error)
```

::end-tabs

### `round`

Rounded to the nearest whole value.

```text
round(number: Int | Float | Decimal): same type
```

**Backends** PostgreSQL only.

```udb
fn whole(x: Float): Float {
  return round(x)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."whole"("_v_x" double precision) RETURNS double precision LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN round("_v_x");
END
$udb$
```

::tab TypeScript

```ts
export async function whole(db: UnifiedDb, args: { x: number }): Promise<number | null>;
```

::tab Go

```go
func (d *DB) Whole(ctx context.Context, x float64) (*float64, error)
```

::end-tabs

### `concat`

The texts joined.

```text
concat(text, …): Text
```

One or more arguments. **Backends** PostgreSQL, Redis.

```udb
fn label(name: Text, sku: Text): Text {
  return concat(name, " (", sku, ")")
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."label"("_v_name" text, "_v_sku" text) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN concat("_v_name", ' (', "_v_sku", ')');
END
$udb$
```

::tab Redis

```lua
F["label"] = function(v_name, v_sku)
do return concat(v_name, " (", v_sku, ")") end
end
routine("label", {"Text", "Text"}, "Text", F["label"])
```

::tab TypeScript

```ts
export async function label(db: UnifiedDb, args: { name: string; sku: string }): Promise<string | null>;
```

::tab Go

```go
func (d *DB) Label(ctx context.Context, name string, sku string) (*string, error)
```

::end-tabs

### `substring`

`length` characters from position `start`, counted from 0.

```text
substring(text: Text, start: Int, length: Int): Text
```

**Backends** PostgreSQL only.

```udb
fn initials(name: Text): Text {
  return substring(name, 0, 2)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."initials"("_v_name" text) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN substr("_v_name", (0)::int + 1, (2)::int);
END
$udb$
```

::tab TypeScript

```ts
export async function initials(db: UnifiedDb, args: { name: string }): Promise<string | null>;
```

::tab Go

```go
func (d *DB) Initials(ctx context.Context, name string) (*string, error)
```

::end-tabs

### `padStart`

The text with `fill` repeated in front up to `width` characters.

```text
padStart(text: Text, width: Int, fill: Text): Text
```

**Backends** PostgreSQL only. The example also uses [`toHex`](#tohex).

```udb
fn orderCode(id: Int): Text {
  return padStart(toHex(id), 8, "0")
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."orderCode"("_v_id" bigint) RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN lpad(to_hex("_v_id"), (8)::int, '0');
END
$udb$
```

::tab TypeScript

```ts
export async function orderCode(db: UnifiedDb, args: { id: rt.IntInput }): Promise<string | null>;
```

::tab Go

```go
func (d *DB) OrderCode(ctx context.Context, id int64) (*string, error)
```

::end-tabs

### `toHex`

An integer in lowercase hexadecimal, without leading zeros.

```text
toHex(n: Int): Text
```

**Backends** PostgreSQL only. Example and output: [`padStart`](#padstart).

### `hex`

Bytes as lowercase hexadecimal, two digits each.

```text
hex(bytes: Bytes): Text
```

**Backends** PostgreSQL only. The example also uses [`randomBytes`](#randombytes).

```udb
fn newToken(): Text {
  return hex(randomBytes(16))
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."newToken"() RETURNS text LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN encode(public.gen_random_bytes((16)::int), 'hex');
END
$udb$
```

::tab TypeScript

```ts
export async function newToken(db: UnifiedDb): Promise<string | null>;
```

::tab Go

```go
func (d *DB) NewToken(ctx context.Context) (*string, error)
```

::end-tabs

### `randomBytes`

`n` cryptographically random bytes, 1 to 1024.

```text
randomBytes(n: Int): Bytes
```

**Backends** PostgreSQL only, through the `pgcrypto` extension, which a push installs. Example and output: [`hex`](#hex).

### `byteAt`

The byte at position `index`, counted from 0, as an `Int` from 0 to 255.

```text
byteAt(bytes: Bytes, index: Int): Int
```

**Backends** PostgreSQL only.

```udb
fn firstByte(data: Bytes): Int {
  return byteAt(data, 0)
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."firstByte"("_v_data" bytea) RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN get_byte("_v_data", (0)::int)::bigint;
END
$udb$
```

::tab TypeScript

```ts
export async function firstByte(db: UnifiedDb, args: { data: Uint8Array }): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) FirstByte(ctx context.Context, data []byte) (*int64, error)
```

::end-tabs

### `epochSeconds`

Whole seconds since 1970-01-01 UTC, at the start of the transaction.

```text
epochSeconds(): Int
```

**Backends** PostgreSQL, Redis.

```udb
fn unixNow(): Int {
  return epochSeconds()
}
```

::tabs output

::tab PostgreSQL

```sql
CREATE OR REPLACE FUNCTION "public"."unixNow"() RETURNS bigint LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  RETURN floor(extract(epoch FROM now()))::bigint;
END
$udb$
```

::tab Redis

```lua
F["unixNow"] = function()
do return seconds() end
end
routine("unixNow", {}, "Int", F["unixNow"])
```

::tab TypeScript

```ts
export async function unixNow(db: UnifiedDb): Promise<bigint | null>;
```

::tab Go

```go
func (d *DB) UnixNow(ctx context.Context) (*int64, error)
```

::end-tabs

---

## Schema functions

These are written in the schema's blocks, not in routines. Their entries are in the [schema reference](/docs/reference/schema#schema-functions): [`env`](/docs/reference/schema#env), [`uuid`](/docs/reference/schema#uuid), [`now`](/docs/reference/schema#now) as a default.
