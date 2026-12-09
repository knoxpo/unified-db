// Relations in both directions: including a customer's orders and their items, and
// filtering products by their category.
import type { UnifiedDb } from "../unified_db.ts";
import { names, show } from "./show.ts";

export async function relations(db: UnifiedDb) {
  const ann = await db.customer.findUnique({ where: { id: 1 }, include: { orders: { include: { items: true } } } });
  show("ann orders", ...(ann?.orders ?? []).map((o) => `${o.id} with ${o.items?.length} items`));
  show("tools", ...names(await db.product.findMany({ where: { category: { is: { name: "Tools" } } }, orderBy: { id: "asc" } })));
}
