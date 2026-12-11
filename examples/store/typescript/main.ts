// The store example in TypeScript, on the `store` datasource alone. go/main.go does the same
// steps and prints the same lines; sources.ts uses all three datasources together.
// Run: STORE_DATABASE_URL=postgres://... node main.ts, or with Bun's built-in driver:
// UDB_ADAPTER=bun bun main.ts (README.md has the steps before it).
// unified_db_store.ts is generated; runtime/ and adapters/ were written once by udb generate
// and belong to this project: no client package is installed.
import { createClient, orderTotal, ordersOf, payOrder, restock } from "./unified_db_store.ts";

const url = process.env.STORE_DATABASE_URL;
if (!url) throw new Error("set STORE_DATABASE_URL");
const adapter =
  process.env.UDB_ADAPTER === "bun"
    ? (await import("./adapters/bun.ts")).bunSql(url)
    : (await import("./adapters/node-postgres.ts")).nodePostgres(url);
const db = await createClient(adapter);

const show = (label: string, ...values: unknown[]) => console.log(`${label}: ${values.map(String).join(", ")}`);
/** PostgreSQL's own message, as the Go client reports it. */
const refused = async (work: Promise<unknown>) => {
  try {
    await work;
    return "accepted";
  } catch (error) {
    const message = (error as Error).message;
    return /^\w+: (.*) \(SQLSTATE \w+\)$/s.exec(message)?.[1] ?? message;
  }
};

try {
  // Start clean so the example can run again. Deleting customers cascades to their orders,
  // items, reviews and follows.
  await db.stockEvent.deleteMany();
  await db.customer.deleteMany();
  await db.product.deleteMany();
  await db.category.deleteMany();
  await db.supplier.deleteMany();

  // A category tree.
  await db.category.create({ data: { id: 1, name: "Hardware" } });
  await db.category.createMany({ data: [{ id: 2, name: "Fasteners", parentId: 1 }, { id: 3, name: "Tools", parentId: 1 }] });
  const roots = await db.category.findMany({ where: { parentId: null }, include: { children: { orderBy: { id: "asc" } } } });
  for (const root of roots) show("categories", `${root.name} > ${root.children?.map((c) => c.name).join(" + ")}`);

  // Products: typed JSON specs, an embedding for similarity, text for search.
  await db.product.createMany({
    data: [
      { id: 1, categoryId: 2, sku: "B-M6", name: "Steel bolt M6", description: "Zinc plated hex bolt for wood and metal.", price: 25, stock: 100, specs: { weightG: 12, color: "silver", thread: "M6x1.0" }, embedding: [1, 0, 0] },
      { id: 2, categoryId: 2, sku: "S-440", name: "Wood screw 4x40", description: "Countersunk screw for timber.", price: 8, stock: 500, specs: { weightG: 4 }, embedding: [0.9, 0.1, 0] },
      { id: 3, categoryId: 3, sku: "H-CLAW", name: "Claw hammer", description: "Steel hammer with a hickory handle.", price: 1500, stock: 10, specs: { weightG: 600, color: "black" }, embedding: [0, 1, 0] },
      { id: 4, categoryId: 3, sku: "D-18V", name: "Cordless drill", description: "Drill with two batteries.", price: 8900, stock: 3, specs: { weightG: 1500 } },
    ],
  });
  show("products", await db.product.count());
  // `thread` is not a declared spec: the `[attribute] Text` line of Specs lets it in.
  show("bolt thread", (await db.product.findUnique({ where: { id: 1 } }))?.specs.thread);
  show("bad specs", await refused(db.product.create({ data: { id: 9, categoryId: 2, sku: "X", name: "x", description: "x", price: 1, stock: 1, specs: { weightG: 0 } } })));

  // Customers with a typed JSON address; tier and created_at are database defaults.
  for (const [id, name, city] of [[1, "Ann", "Pune"], [2, "Bob", "Lisbon"], [3, "Cy", "Austin"]] as const) {
    await db.customer.create({ data: { id, email: `${name.toLowerCase()}@example.com`, name, address: { street: "1 Main St", city, country: "XX" } } });
  }
  // Edges: who follows whom, who wants what, what goes with what, who supplies what.
  await db.follows.createMany({ data: [{ followerId: 1, followeeId: 2 }, { followerId: 2, followeeId: 3 }] });
  await db.wishes.createMany({ data: [{ customerId: 1, productId: 3 }, { customerId: 1, productId: 4 }, { customerId: 3, productId: 4 }] });
  await db.pairs.createMany({ data: [{ baseId: 3, addOnId: 1 }, { baseId: 1, addOnId: 2 }] });
  await db.supplier.createMany({ data: [{ id: 1, name: "Acme" }, { id: 2, name: "Forge" }] });
  await db.supplies.createMany({
    data: [{ supplierId: 1, productId: 1, leadDays: 7 }, { supplierId: 1, productId: 2, leadDays: 7 }, { supplierId: 2, productId: 1, leadDays: 3 }, { supplierId: 2, productId: 3, leadDays: 5 }],
  });
  show("customers", ...(await db.customer.findMany({ orderBy: { id: "asc" } })).map((c) => `${c.name} ${c.tier}`));

  // An order: the keepOrderTotal trigger keeps its total, and orderTotal computes the same.
  await db.order.create({ data: { id: 100, customerId: 1 } });
  await db.orderItem.createMany({ data: [{ orderId: 100, productId: 1, qty: 10, unitPrice: 25 }, { orderId: 100, productId: 3, qty: 1, unitPrice: 1500 }] });
  show("order total from trigger", (await db.order.findUnique({ where: { id: 100 } }))?.total);
  show("order total from function", await orderTotal(db, { orderId: 100 }));
  // Made by the database with objectId() from the crypto plugin: 24 hex digits.
  const ref = (await db.order.findUnique({ where: { id: 100 } }))?.ref ?? "";
  show("order ref", ref.length, /^[0-9a-f]+$/.test(ref));

  // A procedure that refuses a bad amount; the auditStock trigger records each change.
  await restock(db, { productId: 1, amount: 50 });
  show("restock 0", await refused(restock(db, { productId: 1, amount: 0 })));

  // Paying takes stock and promotes the customer through two more triggers.
  await payOrder(db, { orderId: 100 });
  show("order 100", (await db.order.findUnique({ where: { id: 100 } }))?.status);
  show("stock", ...(await db.product.findMany({ where: { id: { in: [1, 3] } }, orderBy: { id: "asc" } })).map((p) => `${p.name} ${p.stock}`));
  show("stock events", ...(await db.stockEvent.findMany({ orderBy: { delta: "asc" } })).map((e) => e.delta));
  show("ann tier", (await db.customer.findUnique({ where: { id: 1 } }))?.tier);
  show("pay again", await refused(payOrder(db, { orderId: 100 })));

  // The checkRating trigger.
  show("rating 7", await refused(db.review.create({ data: { id: 1, productId: 3, customerId: 1, rating: 7, body: "great" } })));
  await db.review.create({ data: { id: 1, productId: 3, customerId: 1, rating: 5, body: "great" } });
  show("reviews", await db.review.count({ where: { product: { is: { name: "Claw hammer" } } } }));

  // Search and similarity.
  show("search", ...(await db.product.search("product_text", "hammer or bolt", 5)).map((hit) => hit.record.name));
  show("nearest", ...(await db.product.nearest("embedding", [1, 0, 0], { limit: 2 })).map((hit) => `${hit.record.name} ${hit.distance.toFixed(3)}`));
  // The graph, through traversal fields: `reach.field(key, { hops })`, typed by the field.
  const names = (found: { name: string }[]) => found.map((r) => r.name);
  show("ann follows", ...names(await db.customer.reach.following([1], { hops: 1 })));
  show("ann reaches", ...names(await db.customer.reach.following([1], { hops: 2 })));
  show("cy followers within 2", ...names(await db.customer.reach.followers([3], { hops: 2 })));
  show("ann wishlist", ...names(await db.customer.reach.wishlist([1], { hops: 1 })));
  show("drill wished by", ...names(await db.product.reach.wishedBy([4], { hops: 1 })));
  show("wishlist 2 steps refused", (await refused(db.customer.reach.wishlist([1], { hops: 2 }))) !== "accepted");
  show("hammer add-ons within 2", ...names(await db.product.reach.addOns([3], { hops: 2 })));
  show("screw is an add-on for", ...names(await db.product.reach.addOnFor([2], { hops: 1 })));
  show("acme supplies", ...names(await db.supplier.reach.supplies([1], { hops: 1 })));
  show("bolt suppliers", ...names(await db.product.reach.suppliers([1], { hops: 1 })));
  // An edge is a table too: its own columns are read like any model's.
  show("bolt lead days", ...(await db.supplies.findMany({ where: { productId: 1 }, orderBy: { leadDays: "asc" } })).map((s) => s.leadDays));

  // Relations both ways.
  const ann = await db.customer.findUnique({ where: { id: 1 }, include: { orders: { include: { items: true } } } });
  show("ann orders", ...(ann?.orders ?? []).map((o) => `${o.id} with ${o.items?.length} items`));
  show("tools", ...(await db.product.findMany({ where: { category: { is: { name: "Tools" } } }, orderBy: { id: "asc" } })).map((p) => p.name));

  // Access: run as a customer, a request sees and changes only what the schema's rules allow
  // for that customer's role. Only the id is passed: the role is read from the row.
  const asAnn = { userId: 1 };
  const ids = (orders: { id: number | bigint }[]) => orders.map((o) => o.id);
  show("ann sees orders", ...ids(await db.as(asAnn, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }))));
  show("order for bob as ann refused", (await refused(db.as(asAnn, (tx) => tx.order.create({ data: { id: 101, customerId: 2 } })))) !== "accepted");
  await db.as(asAnn, (tx) => tx.order.create({ data: { id: 101, customerId: 1 } }));
  show("ann sees customers", ...(await db.as(asAnn, (tx) => tx.customer.findMany())).map((c) => c.name));
  show("cost hidden from ann", (await refused(db.as(asAnn, (tx) => tx.product.findMany()))) !== "accepted");
  await db.customer.create({ data: { id: 4, email: "dee@example.com", name: "Dee", role: "admin", address: { street: "1 Main St", city: "Oslo", country: "XX" } } });
  show("admin sees orders", ...ids(await db.as({ userId: 4 }, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }))));
  show("admin makes ann an admin refused", (await refused(db.as({ userId: 4 }, (tx) => tx.customer.update({ where: { id: 1 }, data: { role: "admin" } })))) !== "accepted");
  show("ann reviews claw hammer", (await refused(db.as(asAnn, (tx) => tx.review.create({ data: { id: 2, productId: 3, customerId: 1, rating: 4, body: "solid" } })))));
  show("ann reviews as bob refused", (await refused(db.as(asAnn, (tx) => tx.review.create({ data: { id: 3, productId: 3, customerId: 2, rating: 4, body: "fake" } })))) !== "accepted");
  show("unknown customer refused", (await refused(db.as({ userId: 99 }, (tx) => tx.order.findMany()))) !== "accepted");

  // A transaction that fails changes nothing.
  await db
    .transaction(async (tx) => {
      await tx.product.update({ where: { id: 1 }, data: { price: 1 } });
      throw new Error("changed my mind");
    })
    .catch(() => {});
  show("price after rollback", (await db.product.findUnique({ where: { id: 1 } }))?.price);

  // An action: a named operation the schema declares, run in the database in one call.
  show("ann orders by action", ...(await ordersOf(db, { customerId: 1 })).map((o) => o.id));
} finally {
  db.close();
}
