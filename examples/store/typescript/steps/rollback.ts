// A transaction that fails changes nothing.
import type { UnifiedDb } from "../unified_db.ts";
import { show } from "./show.ts";

export async function rollback(db: UnifiedDb) {
  await db
    .transaction(async (tx) => {
      await tx.product.update({ where: { id: 1 }, data: { price: 1 } });
      throw new Error("changed my mind");
    })
    .catch(() => {});
  show("price after rollback", (await db.product.findUnique({ where: { id: 1 } }))?.price);
}
