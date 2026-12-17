# Functions

Logic that runs beside the data is written in the schema file, in a small typed language with braces. Every routine is a `fn`; an attribute before it says what else runs it. `udb push` compiles a routine to PL/pgSQL for a PostgreSQL datasource and to a Lua function for a Redis one.

```udb
// The total of an order from its items; 0 when it has none.
fn orderTotal(orderId: Int): Int {
  let total = sum(OrderItem, { orderId: orderId }, (item) => item.qty * item.unitPrice)
  if (total == null) {
    return 0
  }
  return total
}

// Adds stock. A non-positive amount is refused.
@procedure
fn restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise("restock amount must be positive")
  }
  update(Product, { id: productId }, (product) => { stock: product.stock + amount })
}

// Every stock change leaves a row in StockEvent.
@trigger(after, [update], on: Product, when: old.stock != new.stock)
fn auditStock(new: Product?, old: Product?) {
  insert(StockEvent, { productId: new.id, delta: new.stock - old.stock })
}
```

It is not SQL. Names are the file's model and field names, values are checked against the schema, and a mistake is an error when the schema is read. `udb explain FILE ROUTINE` shows what a routine becomes without connecting to anything ([CLI reference](/docs/cli)).

## Declarations

| Written | Is | Run by |
| --- | --- | --- |
| `fn name(p: Type, …): Type { … }` | a function: it returns a value | a routine, a rule, a `@default`, or a client |
| `fn name(p: Type, …) { … }` | a procedure: it returns nothing | a routine or a client |
| `@procedure` before a `fn` | a procedure, said outright. A return type is then refused | the same |
| `@trigger(before, [events], on: Model)` before a `fn` | a trigger | the database, once per row |
| `@action` or `@action(in: datasource)` before a `fn` | an action | a client only |

- A routine takes one attribute, and an attribute is followed by `fn`. The only routine attributes are `@procedure`, `@trigger(…)` and `@action`.
- A routine's name is unique among routines. It cannot be a keyword, a built-in (`now`, `coalesce`, …), a query (`count`, `sum`, …) or a form (`insert`, `findOne`, `each`, …).
- A function must end every path with `return` or `raise`.
- A routine cannot call an action or a trigger.
- There are no overloads.

### Parameters and types

A parameter is `name: Type`. A parameter, a function's result and a typed `let` take these types:

| Type | Notes |
| --- | --- |
| `Bool`, `Int`, `Float`, `Text`, `Uuid`, `Timestamp`, `Date`, `Time`, `Interval`, `Json`, `Bytes` | written without arguments |
| `Decimal(p, s)`, `Varchar(n)` | with their arguments |
| an enum of the schema | by name |

Not accepted: a list (`Int[]`), `Timestamp(p)` and `Time(p)`, `Vector`, `File`, a declared `type`, and a model, except as the parameters of a trigger and the result of an action.

How values fit:

- `Int`, `Float` and `Decimal` mix freely. Arithmetic with a `Float` gives a `Float`.
- `Text` and `Varchar` are one type.
- A text literal fits an enum when it is one of its values: `order.status != "pending"`.
- `null` fits any type.
- Every other type fits only itself.

### Triggers

```udb
@trigger(before, [update], on: Product)
fn touchProduct(new: Product?) {
  new.updatedAt = now()
}

// An order's total follows its items.
@trigger(after, [insert, update, delete], on: OrderItem)
fn keepOrderTotal(new: OrderItem?, old: OrderItem?) {
  let orderId = coalesce(new.orderId, old.orderId)
  update(Order, { id: orderId }, { total: orderTotal(orderId) })
}
```

`@trigger(timing, [events], on: Model, when: condition)`:

| Part | Values |
| --- | --- |
| timing | `before` or `after` |
| events | a list of `insert`, `update`, `delete`, each at most once, at least one |
| `on:` | the model |
| `when:` | optional, last: the trigger runs only for rows where it holds |

- The parameters are `new: Model?` and `old: Model?`, either, both or none. A row the trigger does not take cannot be used in its body.
- A trigger returns no value.
- `new.field = value` changes the row being written, in a `before` trigger on insert or update only. `old` cannot be changed.
- A trigger that runs only on `delete` has no `new` row; one that runs only on `insert` has no `old` row.
- `when` may use `old` only without `insert` among the events, and `new` only without `delete`. It cannot query a model: test that in the body.
- A trigger runs once per row. There are no statement-level triggers.
- A trigger on a `@@shard` model is refused. A trigger on a Redis model is refused.

### Actions

An action is an operation a client runs by name. It runs in one PostgreSQL datasource and is the one routine that may also write models of a Redis datasource. It is covered in [Actions and the outbox](/docs/language/outbox).

## Statements

| Statement | Meaning |
| --- | --- |
| `let x = value` | declares a variable of the value's type |
| `let x: Type = value` | the same with the type written; needed when the value is `null` |
| `let row = findOne(Model, rows)` | the first matching row in primary key order, or a row that equals `null` |
| `let rows = findMany(Model, rows)` | names rows for `each`, `batch`, `chunk` or `return` ([Paging](/docs/language/paging#loops-over-rows)) |
| `x = value` | assigns a variable declared with `let` |
| `new.field = value` | in a `before` trigger: changes the row being written |
| `if (c) { … } else if (c) { … } else { … }` | the condition is a `Bool`, in parentheses |
| `for (i in a..b) { … }` | `i` takes each `Int` from `a` up to, not including, `b` |
| `return value`, `return` | `return value` in a function; bare `return` in a procedure or trigger |
| `raise("message")` | fails the call with that message. The message is a quoted string |
| `insert(Model, { field: value, … })` | inserts one row |
| `update(Model, rows, { field: value, … })` | updates the matching rows |
| `delete(Model, rows)` | deletes the matching rows |
| `name(args)` | calls a procedure |
| `each(rows, (row) => { … })` | runs the body row by row ([Paging](/docs/language/paging#each)) |
| `chunk(n, rows, (row) => { … })` | `each`, at most `n` rows a call; Redis only ([Paging](/docs/language/paging#chunk)) |
| `batch(datasource, rows, (row) => { … })` | a loop that must run as set-based statements; PostgreSQL only ([Paging](/docs/language/paging#batch)) |
| `afterCommit(() => …)` | in an action: Redis writes made after the commit ([Outbox](/docs/language/outbox#aftercommit)) |
| `set(RedisModel, { … })` | in an action, inside `afterCommit`: writes a whole Redis row |

Rules:

- A variable is declared once in a routine, whatever block it is in: two `let x` in the two arms of an `if` is `x is declared twice`.
- A variable that is never used is an error.
- Parameters and loop rows cannot be assigned. A row variable takes no type and cannot be assigned.
- An `insert` must give every required field that has no default.
- An `update` must set at least one field.
- A `;` after a statement is accepted and not needed.

### Which rows

`findOne`, `findMany`, `update`, `delete` and the queries say which rows they mean in one of two ways.

A record, `{ field: value }`, is equality on every field named:

```udb
  let order = findOne(Order, { id: orderId })
  let items = findMany(OrderItem, { orderId: orderId })
```

The values are variables and expressions, never the model's own fields. An empty record is refused: `{}` would mean every row, and leaving the argument out says that.

Anything else is a function of the row that gives a `Bool`:

```udb
fn clear(orderId: Int) {
  delete(OrderItem, { orderId: orderId })
  delete(Order, (order) => order.id == orderId && order.status != "paid")
}
```

The condition must use at least one field of the row, so it cannot silently match every row.

### Computed values

The values of an `insert` or an `update` are a record. A value computed from the row being updated is a function of it:

```udb
  update(Order, { id: orderId }, { status: "paid" })
  update(Product, { id: item.productId }, (product) => { stock: product.stock - item.qty })
```

### Lambdas

A lambda is `(name) => …` with exactly one parameter, or `() => …` for `afterCommit`. It is not a value: it can be written only in the argument places above. These are all of them:

| Place | Form |
| --- | --- |
| which rows | `(row) => condition` |
| an `update`'s values | `(row) => { field: value }` |
| an aggregate's value | `(row) => value` |
| the body of `each`, `chunk`, `batch` | `(row) => { statements }` |
| `afterCommit` | `() => statement` or `() => { statements }` |

## Expressions

| Kind | Forms |
| --- | --- |
| literals | `42`, `-1`, `2.5`, `"text"`, `true`, `false`, `null` |
| names | a variable or parameter; `row.field` for a row variable, a loop row or a lambda's row; `new.field` and `old.field` in a trigger; `auth.name` when the schema declares `auth` |
| arithmetic | `+`, `-`, `*`, `/`, `%` on numbers; unary `-` |
| comparison | `==`, `!=`, `<`, `<=`, `>`, `>=` |
| logic | `&&`, `\|\|`, `!` on `Bool` |
| grouping | parentheses |
| calls | a declared function, a built-in, a query |

Operators bind in this order, loosest first: `||`, then `&&`, then the comparisons, then `+` and `-`, then `*`, `/` and `%`, then unary `!` and `-`.

- Comparisons do not chain: `a < b < c` is refused. Write `a < b && b < c`.
- `<`, `<=`, `>` and `>=` do not apply to `Bool`, `Json`, a row or `null`.
- A row variable is compared only with `null`: `if (order == null)`.
- Null handling and integer division are PostgreSQL's.

### Built-in calls

All fifteen. An argument may be `null` wherever a type is named.

| Call | Result | Meaning | Redis |
| --- | --- | --- | --- |
| `now()` | `Timestamp` | the current time | yes |
| `coalesce(a, b, …)` | the type of the first value that is not `null` | the first argument that is not null. Two or more arguments, all of one type | yes |
| `length(text)` | `Int` | the number of characters | yes |
| `lower(text)` | `Text` | lower case | no |
| `upper(text)` | `Text` | upper case | no |
| `abs(number)` | the argument's type | absolute value | yes |
| `round(number)` | the argument's type | rounded | no |
| `concat(text, …)` | `Text` | the texts joined. One or more arguments | yes |
| `substring(text, start, length)` | `Text` | `length` characters from `start`, counted from 0 | no |
| `padStart(text, width, fill)` | `Text` | `text` padded on the left with `fill` to `width` characters | no |
| `toHex(int)` | `Text` | the integer in hexadecimal | no |
| `hex(bytes)` | `Text` | the bytes in hexadecimal | no |
| `byteAt(bytes, index)` | `Int` | the byte at `index` | no |
| `randomBytes(n)` | `Bytes` | `n` random bytes, from PostgreSQL's `pgcrypto` | no |
| `epochSeconds()` | `Int` | whole seconds since 1970 | yes |

### Queries

A query reads a model and gives one value. `rows` is a record or a function of the row, as above.

| Call | Result | Meaning |
| --- | --- | --- |
| `count(Model)`, `count(Model, rows)` | `Int` | how many rows match |
| `exists(Model)`, `exists(Model, rows)` | `Bool` | whether a row matches |
| `sum(Model, rows, (row) => value)` | the value's number type | the sum, or `null` over no rows |
| `avg(Model, rows, (row) => value)` | `Float` for an `Int` value, else the value's type | the average; not on Redis |
| `min(Model, rows, (row) => value)` | the value's type | the smallest; not over `Bool` or a row |
| `max(Model, rows, (row) => value)` | the value's type | the largest; not over `Bool` or a row |

`rows` may be left out of `sum`, `avg`, `min` and `max`: `max(OrderItem, (item) => item.unitPrice)`. The value must use a field of the row. `sum` and `avg` take numbers.

```udb
fn stats(orderId: Int): Float {
  let lines: Int = count(OrderItem, { orderId: orderId })
  let any = exists(OrderItem, (item) => item.qty > 10 && item.orderId == orderId)
  let all = count(OrderItem)
  let cheapest = min(OrderItem, { orderId: orderId }, (item) => item.unitPrice)
  let dearest = max(OrderItem, (item) => item.unitPrice)
  let mean = avg(OrderItem, { orderId: orderId }, (item) => item.qty)
  if (any && lines > 0 && all > 0 && cheapest != null && dearest != null) {
    return mean
  }
  return 0.0
}
```

## PostgreSQL

`udb push` compiles each routine to PL/pgSQL in the schema `public` (`crates/udb/src/logic.rs`).

| Routine | PostgreSQL |
| --- | --- |
| function | `CREATE OR REPLACE FUNCTION "public"."name"(…) RETURNS type LANGUAGE plpgsql` |
| procedure | `CREATE OR REPLACE PROCEDURE "public"."name"(…)` |
| trigger | a function returning `trigger`, and `CREATE TRIGGER … FOR EACH ROW`, with `WHEN (…)` for `when:` |
| action | a function returning `jsonb` |

What `restock` above becomes, as `udb explain` prints it:

```sql
CREATE OR REPLACE PROCEDURE "public"."restock"("_v_productId" bigint, "_v_amount" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  IF ("_v_amount" <= 0) THEN
    RAISE EXCEPTION USING MESSAGE = 'restock amount must be positive';
  END IF;
  UPDATE "public"."products" AS _t1 SET "stock" = (_t1."stock" + "_v_amount") WHERE (_t1."id" = "_v_productId");
END
$udb$
```

- Every name is quoted and every text value is a literal. No schema text is pasted into SQL.
- A routine pins `search_path` and names everything else with its schema.
- `raise` is `RAISE EXCEPTION`, so the call fails and its transaction rolls back.
- Names keep their case: from SQL, call `orderTotal` as `"orderTotal"`. Generated clients quote it.
- A routine cannot use a `@@tenant` model yet. Push refuses it.

More on what a push does with routines is in [PostgreSQL](/docs/postgresql).

## Redis

A function or procedure whose models are all in one Redis datasource is compiled into that datasource's function library, `udb_DATASOURCE`, and runs there in one call, alone on the server (`crates/udb/src/redis_fn.rs`).

```udb
fn visits(customerId: Int): Int {
  return count(Visit, { customerId: customerId })
}
```

```lua
F["visits"] = function(v_customerId)
do return #scan(M["Visit"], {{"customerId", "==", encv("Int", v_customerId) or NULL}}, {}) end
end
routine("visits", {"Int"}, "Int", F["visits"])
```

A client runs it as `FCALL udb_cache_fn_visits`.

A routine on Redis is held to what one call can do exactly. Refused where the schema is read:

| Refused | Why |
| --- | --- |
| a trigger | a write by any other Redis client would bypass it |
| a parameter, result or `let` of a type other than `Bool`, `Int`, `Text`, `Varchar`, `Uuid`, `Timestamp` or an enum | the library computes with these only |
| a `Float` literal | the same |
| `lower`, `upper`, `round`, `substring`, `padStart`, `toHex`, `hex`, `byteAt`, `randomBytes` | their result would depend on the server |
| `avg` | the same |
| a query that no key, unique value or index answers | a Redis query never walks every row. The error names the field and the `@@index` that would answer it |
| a `raise`, or a call of a routine that can raise, reachable after an `insert`, `update` or `delete` | Redis does not undo the earlier writes of a call. Move the checks before the first write |
| `batch`, `afterCommit`, `set`, `new.field = …`, `return findMany(…)` | not statements of a Redis routine |
| a statement beside a `chunk` loop | the loop is its procedure's whole body ([Paging](/docs/language/paging#chunk)) |

```text
schema.udb:routine `p`: `S.n` has no index on datasource `c` (redis); add `@@index([n])` or query by `k`
schema.udb:routine `p`: this `raise` can fail after a write was made, and Redis does not undo a write; move the checks before the first write
```

What the schema cannot see: a later write of the same call that the library refuses when it runs, such as a taken unique value, leaves the earlier writes of that call made.

## One datasource per routine

A function, procedure or trigger uses models of one datasource. One that names models of two is refused. An action is the exception, within limits ([Outbox](/docs/language/outbox)).

A routine that names no model, such as an identifier generator, belongs to no datasource: with several datasources it goes to each one that calls it, or to every one when nothing does.

## Keyword forms

The same routines can be written with four keywords and SQL-like statements. These older forms still parse and mean the same; the language server marks them deprecated. `udb format` keeps a routine's text exactly as written.

```udb
function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise "restock amount must be positive"
  }
  update Product set { stock: stock + amount } where id == productId
}

trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}
```

| Function form | Keyword form |
| --- | --- |
| `fn f(…): T` | `function f(…): T` |
| `fn p(…)`, `@procedure fn p(…)` | `procedure p(…)` |
| `@trigger(after, [update], on: M, when: c) fn t(new: M?, old: M?)` | `trigger t after update on M when (c)`; `new` and `old` are built-in names |
| `@action fn a(…): R`, `@action(in: s)` | `action a(…): R`, `action a(…) in s` |
| `findOne(M, rows)` | `one(M where c)` |
| `each(findMany(M, rows), (r) => { … })` | `for (r in M where c) { … }` |
| `chunk(n, findMany(M, rows), (r) => { … })` | `for (r in M where c chunk n) { … }` |
| `insert(M, { … })` | `insert M { … }` |
| `update(M, rows, { … })` | `update M set { … } where c` |
| `delete(M, rows)` | `delete M where c` |
| `raise("m")` | `raise "m"` |
| `count(M, rows)`, `exists(M, rows)` | `count(M where c)`, `exists(M where c)` |
| `sum(M, rows, (r) => r.a * r.b)` | `sum(M.a * M.b where c)` |
| `afterCommit(() => set(M, { … }))` | `set M { … }` in an `action` |
| `return findMany(M, rows)` | `return all(M where c)` |

In a keyword-form `where`, and in the values of `update … set`, a bare name is a variable when one is declared and otherwise a field of the queried model; `Model.field` is always the field. A condition that uses no field of its model is refused, so `where id == id` cannot silently match every row:

```text
schema.udb:2:39: the condition uses no field of `A`; write `A.field` for a field that shares a variable's name
```

`batch` has no keyword form.

Reserved words, which cannot name a routine, parameter or variable: `let`, `if`, `else`, `for`, `in`, `return`, `raise`, `insert`, `update`, `delete`, `set`, `where`, `new`, `old`, `null`, `true`, `false`, `one`, `auth`.

## What is refused

Each with a line and column:

- an unknown model, field, variable, function or procedure;
- a wrong number of arguments, or an argument of the wrong type;
- a value of the wrong type for a variable, field, parameter or result;
- a condition that is not a `Bool`;
- a chained comparison;
- a text literal that is not a value of the enum it meets;
- a function that can end without `return`; `return` with a value outside a function;
- using a procedure as a value, or calling a function as a statement;
- a `findMany` variable used after a write or inside a different loop than it was declared in;
- a `findMany` variable used as a value;
- an unused variable, a name declared twice, a keyword as a name.

## Not in the language

- List parameters (`Int[]`) and loops over them.
- Exceptions and handlers; loops other than over rows and `Int` ranges.
- Raw or dynamic SQL.
- Lambdas as values, closures, or lambdas anywhere but the places listed.
- Overloads, statement-level triggers.
- Calling an action from a routine.
