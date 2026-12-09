// A category tree, and products with typed JSON specs, an embedding and searchable text.
import type { UnifiedDb } from "../unified_db.ts";
import { refused, show } from "./show.ts";

export async function catalog(db: UnifiedDb) {
  await db.category.create({ data: { id: 1, name: "Hardware" } });
  await db.category.createMany({ data: [{ id: 2, name: "Fasteners", parentId: 1 }, { id: 3, name: "Tools", parentId: 1 }] });
  const roots = await db.category.findMany({ where: { parentId: null }, include: { children: { orderBy: { id: "asc" } } } });
  for (const root of roots) show("categories", `${root.name} > ${root.children?.map((c) => c.name).join(" + ")}`);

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
}
