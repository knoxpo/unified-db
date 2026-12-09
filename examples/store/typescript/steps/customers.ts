// Customers with a typed JSON address (tier and created_at are database defaults), and a
// row in the memory-only session cache.
import type { UnifiedDb } from "../unified_db.ts";
import { show } from "./show.ts";

export async function customers(db: UnifiedDb) {
  for (const [id, name, city] of [[1, "Ann", "Pune"], [2, "Bob", "Lisbon"], [3, "Cy", "Austin"]] as const) {
    await db.customer.create({ data: { id, email: `${name.toLowerCase()}@example.com`, name, address: { street: "1 Main St", city, country: "XX" } } });
  }
  await db.sessionCache.create({ data: { token: "t-ann", customerId: 1 } });
  show("customers", ...(await db.customer.findMany({ orderBy: { id: "asc" } })).map((c) => `${c.name} ${c.tier}`));
  show("sessions", await db.sessionCache.count());
}
