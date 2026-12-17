// Rules the client applies itself (rules "client") on tables Citus spreads over its nodes,
// and a client limited to one shard key. Needs UDB_CITUS_SHARDED_URL naming a database of a
// Citus coordinator that `udb push` gave clients/rust/sharded/sharded.udb; the test empties
// its tables. With worker nodes added, the statements run in the workers' own sessions, and
// the auth values `as` sets must decide there too.
import assert from "node:assert/strict";
import { test } from "node:test";
import { createClient } from "./sharded/unified_db.ts";
import { adapter } from "./adapter.ts";

const url = process.env.UDB_CITUS_SHARDED_URL;
test("client-checked rules hold on distributed tables", { skip: !url && "set UDB_CITUS_SHARDED_URL" }, async () => {
  const db = await createClient(adapter(url!));
  try {
    await db.order.deleteMany({});
    await db.customer.deleteMany({});
    await db.country.deleteMany({});
    await db.country.create({ data: { code: "in" } });
    for (const id of [1, 2]) {
      await db.customer.create({ data: { id, name: "c" } });
      await db.order.create({ data: { customerId: id, id: 1, country: "in", note: "first" } });
    }
    const buyer = { role: "buyer" as const, userId: 1 };
    // A client limited to a shard key searches that key's rows only.
    assert.equal((await db.order.search("notes", "first", 10)).length, 2);
    assert.equal((await db.shard(1).order.search("notes", "first", 10)).length, 1);

    // As a buyer, with and without the client limited to the buyer's shard key: the buyer's
    // rows only, and writes the rules allow go through.
    for (const client of [db, db.shard(1)]) {
      await client.as(buyer, async (tx) => {
        assert.equal(await tx.order.count({}), 1);
        assert.equal(await tx.order.findUnique({ where: { customerId: 2, id: 1 } }).catch(() => null), null);
        const made = await tx.order.create({ data: { customerId: 1, id: 2, country: "in", note: "second" } });
        assert.equal(Number(made.id), 2);
        assert.equal(await tx.order.updateMany({ where: { customerId: 1 }, data: { note: "edited" } }), 2);
        assert.equal(await tx.order.deleteMany({ where: { customerId: 1, id: 2 } }), 1);
      });
    }
    // A row for another buyer fails the statement that writes it and does not stand.
    await assert.rejects(
      db.as(buyer, (tx) => tx.order.create({ data: { customerId: 2, id: 9, country: "in", note: "stray" } })),
      /violates the rules of role buyer for Order/,
    );
    assert.equal(await db.order.count({ where: { id: 9 } }), 0);
    // Only the buyer's own row was ever changed.
    assert.equal((await db.order.findUnique({ where: { customerId: 2, id: 1 } }))?.note, "first");
  } finally {
    db.close();
  }
});
