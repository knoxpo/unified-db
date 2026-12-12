# UDB syntax, side by side

<table>
<tr><th></th><th>Today (<code>examples/store</code>)</th><th>Function-driven (draft, not decided)</th></tr>
<tr>
<td valign="top"><b>Function</b></td>
<td valign="top"><pre>function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}
</pre></td>
<td valign="top"><pre>fn orderTotal(orderId: Int): Int {
  let total = sum(OrderItem, { orderId: orderId }, (item) =&gt; item.qty * item.unitPrice)
  if (total == null) {
    return 0
  }
  return total
}
</pre></td>
</tr>
<tr>
<td valign="top"><b>Procedure</b></td>
<td valign="top"><pre>procedure payOrder(orderId: Int) {
  let order = one(Order where id == orderId)
  if (order == null) {
    raise "no such order"
  }
  if (order.status != "pending") {
    raise "only a pending order can be paid"
  }
  for (item in OrderItem where OrderItem.orderId == orderId) {
    let product = one(Product where id == item.productId)
    if (product.stock &lt; item.qty) {
      raise "not enough stock"
    }
    update Product set { stock: stock - item.qty } where id == item.productId
  }
  update Order set { status: "paid" } where id == orderId
}
</pre></td>
<td valign="top"><pre>fn payOrder(orderId: Int) {
  let order = findOne(Order, { id: orderId })
  if (order == null) {
    raise("no such order")
  }
  if (order.status != "pending") {
    raise("only a pending order can be paid")
  }
  let items = findMany(OrderItem, { orderId: orderId })
  each(items, (item) =&gt; {
    let product = findOne(Product, { id: item.productId })
    if (product.stock &lt; item.qty) {
      raise("not enough stock")
    }
    update(Product, { id: item.productId }, (product) =&gt; { stock: product.stock - item.qty })
  })
  update(Order, { id: orderId }, { status: "paid" })
}
</pre></td>
</tr>
<tr>
<td valign="top"><b>Trigger, calls the function</b></td>
<td valign="top"><pre>trigger keepOrderTotal after insert, update, delete on OrderItem {
  let orderId = coalesce(new.orderId, old.orderId)
  update Order set { total: orderTotal(orderId) } where id == orderId
}
</pre></td>
<td valign="top"><pre>@trigger(after, [insert, update, delete], on: OrderItem)
fn keepOrderTotal(new: OrderItem?, old: OrderItem?) {
  let orderId = coalesce(new.orderId, old.orderId)
  update(Order, { id: orderId }, { total: orderTotal(orderId) })
}
</pre></td>
</tr>
<tr>
<td valign="top"><b>Action</b></td>
<td valign="top"><pre>action signIn(customerId: Int, token: Text): Customer {
  let customer = one(Customer where id == customerId)
  if (customer == null) {
    raise "no such customer"
  }
  set SessionCache { token: token, customerId: customer.id }
  return customer
}
</pre></td>
<td valign="top"><pre>@action
fn signIn(customerId: Int, token: Text): Customer {
  let customer = findOne(Customer, { id: customerId })
  if (customer == null) {
    raise("no such customer")
  }
  afterCommit(() =&gt; set(SessionCache, { token: token, customerId: customer.id }))
  return customer
}
</pre></td>
</tr>
<tr>
<td valign="top"><b>Action, datasource named</b></td>
<td valign="top"><pre>action signOut(token: Text) in store {
  delete SessionCache where token == token
}
</pre></td>
<td valign="top"><pre>@action(in: store)
fn signOut(token: Text) {
  afterCommit(() =&gt; delete(SessionCache, { token: token }))
}
</pre></td>
</tr>
<tr>
<td valign="top"><b>Client, one datasource</b></td>
<td valign="top"><pre>import { createClient } from "./unified_db_store.ts";
const db = await createClient(adapter);
await db.order.create({ data: { id: 100, customerId: 1 } });
await db.orderItem.createMany({ data: [{ orderId: 100, productId: 1, qty: 10, unitPrice: 25 }, { orderId: 100, productId: 3, qty: 1, unitPrice: 1500 }] });
show("order total from trigger", (await db.order.findUnique({ where: { id: 100 } }))?.total);
show("order total from function", await db.fn.orderTotal(100));
await db.fn.payOrder(100);
</pre></td>
<td valign="top"><pre>import { createClient } from "./udb/store.ts";
import { Order, OrderItem } from "./udb/models.ts";
import { create, createMany, findUnique } from "./udb/core.ts";
import { orderTotal, payOrder } from "./udb/logic.ts";
const db = await createClient(adapter);
await create(db, Order, { id: 100, customerId: 1 });
await createMany(db, OrderItem, [{ orderId: 100, productId: 1, qty: 10, unitPrice: 25 }, { orderId: 100, productId: 3, qty: 1, unitPrice: 1500 }]);
show("order total from trigger", (await findUnique(db, Order, { id: 100 }))?.total);
show("order total from function", await orderTotal(db, { orderId: 100 }));
await payOrder(db, { orderId: 100 });
</pre></td>
</tr>
<tr>
<td valign="top"><b>Client, three datasources</b></td>
<td valign="top"><pre>import { createClient } from "./unified_db.ts";
const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(env("IDENTITY_DATABASE_URL")),
  store: nodePostgres(env("STORE_DATABASE_URL")),
  tasks: nodeRedis(await redis({ url: env("TASKS_REDIS_URL") }).connect()),
});
const signedIn = await store.action.signIn(900, "t-zed-2");
await store.action.signOut("t-zed-2");
</pre></td>
<td valign="top"><pre>import { createClient } from "./udb/client.ts";
import { signIn, signOut } from "./udb/logic.ts";
const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(env("IDENTITY_DATABASE_URL")),
  store: nodePostgres(env("STORE_DATABASE_URL")),
  tasks: nodeRedis(await redis({ url: env("TASKS_REDIS_URL") }).connect()),
});
const signedIn = await signIn(store, { customerId: 900, token: "t-zed-2" });
await signOut(store, { token: "t-zed-2" });
</pre></td>
</tr>
</table>

## Open choices made in the right column

- **`fn` for every routine.** A return type makes it a function, none makes it a procedure. `@trigger(…)` and `@action` are attributes before `fn`, in the style of model attributes. Keeping the four keywords (`function`, `procedure`, `trigger`, `action`) and changing only the bodies is the smaller alternative.
- **A trigger takes `new` and `old` as parameters**, typed `Model?`, instead of having them as built-in names.
- **Conditions are records**: `{ orderId: orderId }` means equality on every field named. Anything else (ranges, `||`, comparisons between fields) needs a second form that is not drawn here, for example a function `(item) => item.qty > 0`.
- **A value computed from the row is a function of the row**: `(product) => { stock: product.stock - item.qty }`. Today's `{ stock: stock - item.qty }` reads `stock` as the field without saying so.
- **`sum(Model, where, (row) => expression)`** for the aggregate.
- **`raise("…")`, `findOne`, `findMany`, `update`, `set`, `delete`, `each`, `afterCommit` are functions.** `let`, `if` and `return` stay statements.
- **`each(items, …)` in `payOrder`, not `batch`.** Today's loop runs row by row, and the row keeps that meaning so both sides do the same thing. The set-based form would be `batch(store, items, (item) => …)`.
- **`afterCommit(() => …)` in the actions.** Today's `set` and `delete` of a redis model are queued and made after the commit without saying so; the right column says it. That matches decision 13 and is the one place the two sides differ in more than spelling.
- **Client: one named export per routine and per model, the client passed first, arguments by name**: `payOrder(db, { orderId: 100 })`. Today's is `db.fn.payOrder(100)`, positional. The file names under `./udb/` are invented.
- **Client model calls** (`create(db, Order, …)`) follow the same shape. Keeping `db.order.create(…)` and changing only routine calls is the smaller alternative.
- **Not drawn:** how a function declares the engines it runs on, lambdas as a general language feature (closures, where they may appear), and what the checker refuses.

## About the left column

- Routines are `examples/store/logic.udb` lines 9-15, 26-42, 54-57, 76-83 and 85-87, unchanged.
- No procedure in `examples/store` calls a function today. The trigger row is where `orderTotal` is consumed inside the database; the client rows are where it is consumed as a value.
- Client lines are from `examples/store/typescript/main.ts` (7, 15, 73-76, 86) and `sources.ts` (10, 18-22, 57, 59), with comment lines left out and the two-space indent of lines inside a function removed.
