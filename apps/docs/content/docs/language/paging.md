# Paging, loops and batches

This page covers the parts of the language that bound how many rows one call touches: `@@paging` on a Redis model, and the three loops over rows a routine can write, `each`, `chunk` and `batch`.

| Construct | Where | What it does |
| --- | --- | --- |
| `@@paging(…)` | a model in a Redis datasource | picks how a client pages the model's queries: by cursor, by offset, or either |
| `each(rows, (row) => { … })` | PostgreSQL and Redis routines | runs the body row by row, inside one call |
| `chunk(n, rows, (row) => { … })` | Redis procedures | `each` taken at most `n` rows a call; the client repeats the call until the rows are done |
| `batch(datasource, rows, (row) => { … })` | PostgreSQL routines | a loop that must compile to set-based statements, or the schema is refused |

## Paging a Redis model

```udb
model Visit in cache {
  id         Uuid      @id @default(uuid())
  customerId Int
  at         Timestamp @default(now())

  @@index([customerId, at])
  @@paging(cursor, offset, max: 500)
}
```

`@@paging` takes `cursor`, `offset` or both, and `max: n` with `offset`:

| Form | Allows |
| --- | --- |
| `@@paging(cursor)` | `findPage` |
| `@@paging(offset)` | `skip` on `findMany`, with `skip + take` at most 1000 |
| `@@paging(offset, max: n)` | the same with `skip + take` at most `n` |
| `@@paging(cursor, offset)`, `@@paging(cursor, offset, max: n)` | either, per query |

Rules, refused where the schema is read:

- `@@paging` is for a model in a Redis datasource. A PostgreSQL model takes none.
- The model needs an `@@index`: paging walks the rows of an index.
- `max` is a whole number, 1 or more, and needs `offset`.
- `@@paging` with neither `cursor` nor `offset` is refused.

A model without `@@paging` takes `take` alone. Neither kind is on unless the schema says so, and the function library refuses the one a model did not pick:

```text
Session has no @@paging(offset): it takes no skip
Session has no @@paging(cursor)
```

| | `@@paging(cursor)` | `@@paging(offset)` |
| --- | --- | --- |
| The query | `findPage({ where, take, after })` gives `{ rows, next }`; pass `next` as `after` | `findMany({ where, take, skip })` |
| What a page costs | its own rows, however far in it is | every row before it too: they are read and thrown away |
| The bound | none | `skip + take` is at most `max`; `skip` needs `take` |
| Jump to page n | no: pages are walked in order | yes |

- A cursor is the index entry the page stopped at, not a row count, so it stays right when rows before it come and go.
- A cursor belongs to its query. One that lies outside the range the query reads is refused: `the cursor is not one of this query`.
- `max` bounds the work of one call: an offset query reads `skip + take` rows while nothing else runs on the server.

The client calls are in [Redis](/docs/redis) and [Clients](/docs/clients).

### PostgreSQL models

A PostgreSQL model takes no `@@paging`. Its generated client pages with `take`, `skip` and a cursor on the primary key without the schema saying anything ([TypeScript](/docs/clients/typescript)).

## Loops over rows

### findMany

`findMany(Model)` or `findMany(Model, rows)` names the rows a loop runs over. It is written where it is used, as in `each(findMany(Visit, { customerId: customerId }), (visit) => { … })`, or held in a variable first, as `payOrder` does below.

`let rows = findMany(…)` does not read anything. The rows are read where `each`, `chunk`, `batch` or `return` uses the variable. So the use must see what the declaration saw, and a write, a procedure call, a function call or a loop boundary between the two is refused:

```text
schema.udb:6:7: the rows of `rows` are read here, not where it is declared, and a write or a loop lies between the two; write `findMany(…)` here
```

A `findMany` variable is not a value: it cannot be passed to `count` or compared. `findMany` takes no order and no limit.

### each

```udb
// Pays a pending order and takes its items out of stock, all or nothing.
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

`each(rows, (row) => { … })` runs its body once per row, each run seeing what the one before wrote.

- On PostgreSQL the rows come in primary key order, and the loop runs inside the routine's one transaction: all of it commits or none.
- On Redis every matching row is read, then put in key order, before the body runs, all inside the one call. Nothing else runs on the server meanwhile, and the loop is unbounded. `udb explain` marks it so.

The keyword form is `for (row in Model where condition) { … }`.

There is also a loop over a range of integers, `for (i in a..b) { … }`, where `i` takes each `Int` from `a` up to, not including, `b`.

### chunk

`chunk` is `each` taken at most `n` rows a call, for a loop over the rows of a Redis model.

```udb
fn expire(customerId: Int) {
  chunk(500, findMany(Session, { customerId: customerId }), (s) => {
    delete(Session, { token: s.token })
  })
}
```

The keyword form is `for (s in Session where Session.customerId == customerId chunk 500) { … }`.

Each call reads at most 500 rows along the index that answers the loop, from where the call before stopped, runs the body on each, and answers where it stopped, or nothing at the end. The generated clients call again until then: `await expire(db, { customerId: 7 })` returns when the rows are done. `udb explain` shows it:

```text
procedure expire(customerId: Int)    datasource cache (redis)
  call  FCALL udb_cache_fn_expire 0 <16 random bytes> <customerId> <where the call before stopped>
  cost  1 round trip for every 500 rows; each call runs alone on the server, the calls together do not
  for (s in Session where … chunk 500)
      along the index (customerId), equality on customerId: ZRANGEBYLEX Session@index:customerId, O(log N + M) for the M entries in that range of N; then HGETALL per entry, O(fields)
      at most 500 rows a call, in the order of the index; the call answers where it stopped and the client calls again from there
      not atomic across calls: another client's writes may fall between two chunks, and a failure leaves the chunks before it made
```

What that means:

- **Each call is whole; the calls together are not.** Another client's writes may fall between two chunks, and a call that fails leaves the chunks before it made.
- The rows come in the order of the index, not of the key as in a plain `each`.
- The rows of a chunk are read before its body runs, so what the body writes does not move the place the next call starts from.

Refused where the schema is read:

| Refused | Message says |
| --- | --- |
| `chunk` in a routine over PostgreSQL models, or in an action | `chunk` is for a loop over the rows of a redis model; in PostgreSQL a loop runs inside one transaction, and `batch` makes it set-based |
| a statement beside the loop, or `chunk` in a function | a loop with `chunk` is the whole body of a procedure |
| a `return` inside it | the call hands back where the loop stopped |
| a routine that calls the procedure | it would run the first chunk only |
| a count that is not a whole number, 1 or more | `chunk` takes how many rows a call handles first |

### batch

`batch` is a loop that must run as set-based statements. `udb push` compiles it to statements over the whole set, whatever the number of rows: one that finds the first check to fail, then one per write.

```udb
fn ship(orderId: Int) {
  batch(db, findMany(OrderItem, { orderId: orderId }), (item) => {
    let product = findOne(Product, { id: item.productId })
    if (product.stock < item.qty) {
      raise("not enough stock")
    }
    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })
  })
}
```

The statements that body becomes:

```sql
SELECT CASE WHEN (_t2."stock" < _t1."qty") THEN 1 END INTO _udb_check FROM "public"."OrderItem" AS _t1 LEFT JOIN "public"."Product" AS _t2 ON (_t2."id" = _t1."productId") WHERE (_t1."orderId" = "_v_orderId") AND ((_t2."stock" < _t1."qty")) ORDER BY _t1."orderId", _t1."productId" LIMIT 1;
IF _udb_check = 1 THEN RAISE EXCEPTION USING MESSAGE = 'not enough stock'; END IF;
UPDATE "public"."Product" AS _t3 SET "stock" = (_t3."stock" - _t1."qty") FROM "public"."OrderItem" AS _t1 LEFT JOIN "public"."Product" AS _t2 ON (_t2."id" = _t1."productId") WHERE (_t1."orderId" = "_v_orderId") AND (_t3."id" = _t1."productId");
```

`batch` names its datasource first. Leaving it out, or naming one the schema does not declare, is an error that lists the datasources. Every model in it, the rows included, must belong to that datasource. Also refused: a `batch` inside a `batch`, a `batch` over a Redis datasource, and `afterCommit` inside one.

Row by row, a run sees what the runs before it wrote. Set-based, a statement sees the rows as they were before it. The two agree only when no run reads or rewrites what another wrote. The parser proves that from the schema's keys, or refuses the `batch` with the reason and points to `each`. The rules are conservative: a body that is independent in fact but not by these rules is refused, never run wrongly.

| Rule | Detail |
| --- | --- |
| Shape | reads first, `let x = findOne(Model, key)`; then checks, `if (condition) { raise("…") }` with no `else`; then writes, `insert`, `update`, `delete`. Anything else in the body is refused: a loop, a `let` of a value, an assignment, a procedure call, an `if` that does more than `raise`, `return` |
| Keys | `findOne`, `update` and `delete` name their row by equality on every field of the model's key or of one of its unique indexes, with values from the loop's row and from what is fixed outside the loop |
| Distinct rows | the fields of the row that an `update`'s key uses, together with the fields the rows were chosen by with `{ field: value }`, must hold a key or unique index of the model looped over. `OrderItem` above has `@@id([orderId, productId])` and the loop fixes `orderId`, so two rows cannot name one product |
| One write per model | never to the model looped over, and never changing a field the write finds its row by |
| No hidden reads | no declared function is called and no model is queried inside the body. A `delete`, or an `update` of a referenced field, must not reach through a foreign key the rows of a model the batch reads |
| Triggers | no trigger the writes fire, nor anything such a trigger calls or sets off, may write a model the batch reads or writes |
| Checks | the first row in key order that fails any check, and that row's first failing check, give the message, as the row loop would |

A batch gives what `each` with the same body gives, except the order in which rows are written, which a batch says does not matter.

The trigger rule needs every routine of the schema, so it is checked when the whole schema is read, and reported at the routine that holds the batch. A file parsed alone does not see triggers declared in a file that imports it.

## Limits

| Not built | Use instead |
| --- | --- |
| `chunk` on PostgreSQL | `batch`, or `each` inside the one transaction |
| `batch` over a Redis datasource | `each`, which is one function call already, or `chunk` |
| a batch or loop over a list parameter | a loop in the client |
| conditional writes in a `batch`, and aggregating rows that name the same target | `each` |
| order and limit on `findMany` | a query from the client |
| a cursor that pages a PostgreSQL model by anything but its primary key | `skip` and `take` |
