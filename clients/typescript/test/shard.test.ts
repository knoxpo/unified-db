// A client limited by `shard` keeps every statement on a `@@shard(key:)` model to that key, so
// Citus routes it to one node; an unlimited query that does not pin the key is warned about,
// or refused with `strictShards`. Runs without a server.
import assert from "node:assert/strict";
import { test } from "node:test";
import { Orm } from "../runtime/orm.ts";
import type { Executor, Schema } from "../runtime/orm.ts";

class Fake implements Executor {
  sql: { query: string; params: unknown[] }[] = [];
  async execute(_transaction: unknown, operation: any): Promise<any> {
    if (operation === "Begin") return { Transaction: 1 };
    if (operation === "Rollback" || operation === "Commit") return "Ok";
    this.sql.push(operation.Sql);
    return { Rows: { columns: [], rows: [], affected: 0 } };
  }
}

const int = (column: string) => ({ Scalar: { column, ty: "Int" as const, nullable: false, default: null } });
const model = (name: string, fields: string[], shard: Schema["models"][number]["shard"]) => ({
  name,
  table: name,
  namespace: "public",
  fields: fields.map((f) => ({ name: f, kind: int(f) })),
  primary_key: fields,
  unique: [],
  indexes: [],
  search: [],
  edge: null,
  shard,
});
const SCHEMA: Schema = {
  enums: [],
  models: [model("Order", ["customerId", "id"], { Key: "customerId" }), model("Country", ["id"], "Reference")],
};
const invalid = { code: "Invalid" };

test("a shard-limited client adds the key to reads and writes and refuses another key", async () => {
  const fake = new Fake();
  const db = new Orm(fake, SCHEMA).shard(5);
  await db.findMany("Order", { where: { id: 1 } });
  await db.count("Order");
  await db.deleteMany("Order");
  await db.updateMany("Order", { where: { id: 2 }, data: { id: 3 } });
  for (const { query, params } of fake.sql) {
    assert.match(query, /"customerId" = \$\d/, query);
    assert.ok(params.some((p) => JSON.stringify(p, (_, v) => (typeof v === "bigint" ? `${v}` : v)) === '{"Int":"5"}'), query);
  }
  // A unique key without the shard key is completed from it.
  fake.sql = [];
  assert.equal(await db.findUnique("Order", { where: { id: 1 } }), null);
  assert.match(fake.sql[0].query, /"customerId" = \$\d/);
  // Create fills the key; the fake stores nothing, so the read back finds no row.
  fake.sql = [];
  await assert.rejects(db.create("Order", { data: { id: 9 } }), { code: "NotFound" });
  assert.match(fake.sql[0].query, /^INSERT .*"customerId"/);
  // Another key is refused before any statement.
  fake.sql = [];
  await assert.rejects(db.create("Order", { data: { customerId: 6, id: 9 } }), invalid);
  await assert.rejects(db.findUnique("Order", { where: { customerId: 6, id: 1 } }), invalid);
  assert.equal(fake.sql.length, 0);
  // Reference tables are not limited.
  await db.findMany("Country");
  assert.doesNotMatch(fake.sql[0].query, /customerId/);
  // The limit holds inside a transaction.
  fake.sql = [];
  await db.transaction((tx) => tx.findMany("Order"));
  assert.match(fake.sql[0].query, /"customerId" = \$\d/);
  assert.throws(() => new Orm(fake, SCHEMA).shard(null), invalid);
});

test("a query that does not pin the shard key warns once per model, or is refused when strict", async (t) => {
  const warn = t.mock.method(console, "warn", () => {});
  const fake = new Fake();
  const db = new Orm(fake, SCHEMA);
  await db.findMany("Order", { where: { customerId: 5 } });
  await db.findMany("Order", { where: { customerId: { in: [5, 6] } } });
  await db.findMany("Order", { where: { AND: [{ id: 1 }, { customerId: { equals: 5 } }] } });
  await db.findMany("Order", { where: { OR: [{ customerId: 5 }, { customerId: 6 }] } });
  await db.findMany("Country");
  assert.equal(warn.mock.callCount(), 0);
  await db.findMany("Order", { where: { id: 1 } });
  await db.count("Order", { where: { OR: [{ customerId: 5 }, { id: 2 }] } });
  await db.findMany("Order", { where: { customerId: { not: 5 } } });
  assert.equal(warn.mock.callCount(), 1);
  assert.match(String(warn.mock.calls[0].arguments[0]), /`Order` is sharded by `customerId`/);

  const strict = new Orm(fake, SCHEMA);
  strict.strictShards = true;
  const before = fake.sql.length;
  await assert.rejects(strict.findMany("Order"), invalid);
  await assert.rejects(strict.deleteMany("Order", { where: { id: 1 } }), invalid);
  await assert.rejects(strict.transaction((tx) => tx.count("Order")), invalid);
  assert.equal(fake.sql.length, before);
  await strict.shard(5).findMany("Order");
});
