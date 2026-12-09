// Full-text search (ts_rank) and nearest neighbours (pgvector cosine).
import type { UnifiedDb } from "../unified_db.ts";
import { show } from "./show.ts";

export async function search(db: UnifiedDb) {
  show("search", ...(await db.product.search("product_text", "hammer or bolt", 5)).map((hit) => hit.record.name));
  show("nearest", ...(await db.product.nearest("embedding", [1, 0, 0], { limit: 2 })).map((hit) => `${hit.record.name} ${hit.distance.toFixed(3)}`));
}
