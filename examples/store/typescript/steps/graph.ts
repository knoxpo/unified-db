// The graph: four edge models, walked through traversal fields with
// `reach(field, key, { hops })`, typed by the field.
import type { UnifiedDb } from "../unified_db.ts";
import { names, refused, show } from "./show.ts";

export async function graph(db: UnifiedDb) {
  // Who follows whom, who wants what, what goes with what, who supplies what.
  await db.follows.createMany({ data: [{ followerId: 1, followeeId: 2 }, { followerId: 2, followeeId: 3 }] });
  await db.wishes.createMany({ data: [{ customerId: 1, productId: 3 }, { customerId: 1, productId: 4 }, { customerId: 3, productId: 4 }] });
  await db.pairs.createMany({ data: [{ baseId: 3, addOnId: 1 }, { baseId: 1, addOnId: 2 }] });
  await db.supplier.createMany({ data: [{ id: 1, name: "Acme" }, { id: 2, name: "Forge" }] });
  await db.supplies.createMany({
    data: [{ supplierId: 1, productId: 1, leadDays: 7 }, { supplierId: 1, productId: 2, leadDays: 7 }, { supplierId: 2, productId: 1, leadDays: 3 }, { supplierId: 2, productId: 3, leadDays: 5 }],
  });

  show("ann follows", ...names(await db.customer.reach("following", [1], { hops: 1 })));
  show("ann reaches", ...names(await db.customer.reach("following", [1], { hops: 2 })));
  show("cy followers within 2", ...names(await db.customer.reach("followers", [3], { hops: 2 })));
  show("ann wishlist", ...names(await db.customer.reach("wishlist", [1], { hops: 1 })));
  show("drill wished by", ...names(await db.product.reach("wishedBy", [4], { hops: 1 })));
  // An edge between two models is walked one step.
  show("wishlist 2 steps refused", (await refused(db.customer.reach("wishlist", [1], { hops: 2 }))) !== "accepted");
  show("hammer add-ons within 2", ...names(await db.product.reach("addOns", [3], { hops: 2 })));
  show("screw is an add-on for", ...names(await db.product.reach("addOnFor", [2], { hops: 1 })));
  show("acme supplies", ...names(await db.supplier.reach("supplies", [1], { hops: 1 })));
  show("bolt suppliers", ...names(await db.product.reach("suppliers", [1], { hops: 1 })));
  // An edge is a table too: its own columns are read like any model's.
  show("bolt lead days", ...(await db.supplies.findMany({ where: { productId: 1 }, orderBy: { leadDays: "asc" } })).map((s) => s.leadDays));
}
