// Access rules: run as a role, a request sees and changes only what the schema's rules allow.
// The program's own connection, used by every other step, is not restricted.
import type { Auth, UnifiedDb } from "../unified_db.ts";
import { names, refused, show } from "./show.ts";

const ann: Auth = { role: "customer", userId: 1 };
const admin: Auth = { role: "admin", userId: 0 };
const ids = (orders: { id: number | bigint }[]) => orders.map((o) => o.id);

export async function access(db: UnifiedDb) {
  show("ann sees orders", ...ids(await db.as(ann, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }))));
  show("order for bob as ann refused", (await refused(db.as(ann, (tx) => tx.order.create({ data: { id: 101, customerId: 2 } })))) !== "accepted");
  await db.as(ann, (tx) => tx.order.create({ data: { id: 101, customerId: 1 } }));
  show("ann sees customers", ...names(await db.as(ann, (tx) => tx.customer.findMany())));
  // Product.cost is @deny(read, customer), so reading whole products is refused.
  show("cost hidden from ann", (await refused(db.as(ann, (tx) => tx.product.findMany()))) !== "accepted");
  show("admin sees orders", ...ids(await db.as(admin, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }))));

  const review = (id: number, customerId: number) => refused(db.as(ann, (tx) => tx.review.create({ data: { id, productId: 3, customerId, rating: 4, body: "solid" } })));
  show("ann reviews claw hammer", await review(2, 1));
  show("ann reviews as bob refused", (await review(3, 2)) !== "accepted");
}
