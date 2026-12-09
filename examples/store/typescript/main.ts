// The store example in TypeScript. go/main.go does the same steps and prints the same lines.
// Run: DATABASE_URL=postgres://... node main.ts, or with Bun's built-in driver:
// UDB_ADAPTER=bun bun main.ts (README.md has the steps before it).
// unified_db.ts is generated; runtime/ and adapters/ were written once by udb generate and
// belong to this project: no client package is installed.
// Each step lives in steps/, one file per feature, run in the order below.
import { createClient, type UnifiedDb } from "./unified_db.ts";
import { catalog } from "./steps/catalog.ts";
import { customers } from "./steps/customers.ts";
import { orders } from "./steps/orders.ts";
import { search } from "./steps/search.ts";
import { graph } from "./steps/graph.ts";
import { relations } from "./steps/relations.ts";
import { access } from "./steps/access.ts";
import { rollback } from "./steps/rollback.ts";

const url = process.env.DATABASE_URL;
if (!url) throw new Error("set DATABASE_URL");
const adapter =
  process.env.UDB_ADAPTER === "bun"
    ? (await import("./adapters/bun.ts")).bunSql(url)
    : (await import("./adapters/node-postgres.ts")).nodePostgres(url);
const db = await createClient(adapter);

/** Start clean so the example can run again. Deleting customers cascades to their orders,
 * items, reviews and edges. */
async function reset(db: UnifiedDb) {
  await db.sessionCache.deleteMany();
  await db.stockEvent.deleteMany();
  await db.customer.deleteMany();
  await db.product.deleteMany();
  await db.category.deleteMany();
  await db.supplier.deleteMany();
}

try {
  for (const step of [reset, catalog, customers, orders, search, graph, relations, access, rollback]) await step(db);
} finally {
  db.close();
}
