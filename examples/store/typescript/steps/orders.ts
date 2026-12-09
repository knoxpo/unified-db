// The schema's logic: a function, two procedures and the triggers they set off.
import type { UnifiedDb } from "../unified_db.ts";
import { refused, show } from "./show.ts";

export async function orders(db: UnifiedDb) {
  const order = () => db.order.findUnique({ where: { id: 100 } });

  // The keepOrderTotal trigger keeps the total, and the orderTotal function computes the same.
  await db.order.create({ data: { id: 100, customerId: 1 } });
  await db.orderItem.createMany({ data: [{ orderId: 100, productId: 1, qty: 10, unitPrice: 25 }, { orderId: 100, productId: 3, qty: 1, unitPrice: 1500 }] });
  show("order total from trigger", (await order())?.total);
  show("order total from function", await db.fn.orderTotal(100));
  // Made by the database with objectId() from the crypto plugin: 24 hex digits.
  const ref = (await order())?.ref ?? "";
  show("order ref", ref.length, /^[0-9a-f]+$/.test(ref));

  // A procedure that refuses a bad amount; the auditStock trigger records each change.
  await db.fn.restock(1, 50);
  show("restock 0", await refused(db.fn.restock(1, 0)));

  // Paying takes stock and promotes the customer through two more triggers.
  await db.fn.payOrder(100);
  show("order 100", (await order())?.status);
  show("stock", ...(await db.product.findMany({ where: { id: { in: [1, 3] } }, orderBy: { id: "asc" } })).map((p) => `${p.name} ${p.stock}`));
  show("stock events", ...(await db.stockEvent.findMany({ orderBy: { delta: "asc" } })).map((e) => e.delta));
  show("ann tier", (await db.customer.findUnique({ where: { id: 1 } }))?.tier);
  show("pay again", await refused(db.fn.payOrder(100)));

  // The checkRating trigger.
  show("rating 7", await refused(db.review.create({ data: { id: 1, productId: 3, customerId: 1, rating: 7, body: "great" } })));
  await db.review.create({ data: { id: 1, productId: 3, customerId: 1, rating: 5, body: "great" } });
  show("reviews", await db.review.count({ where: { product: { is: { name: "Claw hammer" } } } }));
}
