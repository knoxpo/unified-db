// Nearest-neighbor queries on PostgreSQL with pgvector. Needs UDB_PGVECTOR_URL naming an empty
// database that `udb push` gave test/vector/docs.udb.
import assert from "node:assert/strict";
import { test } from "node:test";
import { encode } from "unified-db-client";
import { SCHEMA, UnifiedDb } from "./vector/unified_db.ts";

test("a vector travels as the text pgvector reads, and a wrong length is rejected", () => {
  assert.deepEqual(encode({ Vector: 3 }, [1, 2.5, -3]), { Text: "[1,2.5,-3]" });
  assert.equal(encode({ Vector: 3 }, null), "Null");
  for (const wrong of [[1, 2], [1, 2, NaN], "[1,2,3]", [1, 2, "3"]]) {
    assert.throws(() => encode({ Vector: 3 }, wrong), { code: "Invalid" });
  }
});

const url = process.env.UDB_PGVECTOR_URL;
test("nearest returns the closest records first, with distances", { skip: !url && "set UDB_PGVECTOR_URL" }, async () => {
  const db = new UnifiedDb(await (await import("unified-db-client/pg")).connect(url!, SCHEMA));
  try {
    await db.doc.createMany({
      data: [
        { id: 1, title: "x axis", topic: "axis", embedding: [1, 0, 0] },
        { id: 2, title: "y axis", topic: "axis", embedding: [0, 1, 0] },
        { id: 3, title: "near x", topic: "other", embedding: [0.9, 0.1, 0] },
        { id: 4, title: "no embedding", topic: "other", embedding: null },
      ],
    });
    // Vectors come back as numbers; a record without one is never a neighbor.
    assert.deepEqual((await db.doc.findUnique({ where: { id: 3 } }))?.embedding, [0.9, 0.1, 0]);
    const cosine = await db.doc.nearest("embedding", [1, 0, 0], { limit: 10 });
    assert.deepEqual(cosine.map((hit) => hit.record.id), [1n, 3n, 2n]);
    assert.equal(cosine[0].distance, 0);
    assert.ok(cosine[1].distance > 0 && cosine[1].distance < cosine[2].distance);

    const l2 = await db.doc.nearest("embedding", [0, 1, 0], { limit: 1, metric: "l2" });
    assert.deepEqual(l2.map((hit) => [hit.record.id, hit.distance]), [[2n, 0]]);
    const filtered = await db.doc.nearest("embedding", [1, 0, 0], { limit: 10, where: { topic: "other" } });
    assert.deepEqual(filtered.map((hit) => hit.record.id), [3n]);

    await assert.rejects(db.doc.nearest("embedding", [1, 0], { limit: 1 }), { code: "Invalid" });
    await assert.rejects(db.doc.nearest("title", [1, 0, 0], { limit: 1 }), { code: "Invalid" });
    await assert.rejects(db.doc.create({ data: { id: 5, title: "t", topic: "t", embedding: [1, 2] } }), { code: "Invalid" });
  } finally {
    db.close();
  }
});
