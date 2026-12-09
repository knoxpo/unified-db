// A read with include: on PostgreSQL the whole tree is one statement that selects only the
// requested columns and filters, orders and slices each relation inside the statement; a
// backend without `textReader` reads one statement per relation level. Both give the same
// records. The PostgreSQL part needs UDB_PG_URL; it creates and drops its own tables.
import assert from "node:assert/strict";
import { test } from "node:test";
import { Orm } from "../runtime/orm.ts";
import type { Executor, Type, Value } from "../runtime/orm.ts";
import { connect } from "../runtime/postgres.ts";
import { SCHEMA } from "./unified_db.ts";
import { adapter } from "./adapter.ts";
import { counting, create, drop, fill, names, schema } from "./orders.ts";

/** Answers every statement with no rows and records it; reads text like PostgreSQL. */
class Fake implements Executor {
  log: any[] = [];
  async execute(_transaction: unknown, operation: any): Promise<any> {
    this.log.push(operation);
    if (operation === "Begin") return { Transaction: 1 };
    if (operation === "Rollback") return "Ok";
    return { Rows: { columns: [], rows: [], affected: 0 } };
  }
  textReader(_type: Type): (text: string | null) => Value {
    return (text) => (text === null ? "Null" : { Text: text });
  }
}

test("an include tree is one parameterized statement of the selected columns", async () => {
  const fake = new Fake();
  const hostile = `x'; DROP TABLE "User"; --`;
  await new Orm(fake, SCHEMA).findMany("User", {
    where: { name: hostile },
    select: { email: true },
    take: 3,
    include: {
      posts: {
        where: { title: { contains: hostile } },
        orderBy: { views: "desc" },
        take: 2,
        skip: 1,
        select: { title: true },
        include: { likes: { select: { stars: true } } },
      },
      profile: { select: { bio: true } },
    },
  });
  assert.deepEqual(fake.log.map((op) => (typeof op === "string" ? op : "Sql")), ["Sql"], "no transaction, one statement");
  const { query, params } = fake.log[0].Sql;
  assert.equal(
    query,
    'SELECT t0."email", (SELECT COALESCE(json_agg(j1s.e ORDER BY j1s.n), \'[]\') FROM (SELECT ' +
      'json_build_array(j1."title"::text, (SELECT COALESCE(json_agg(json_build_array(j2."stars"::text) ' +
      'ORDER BY j2."userId" ASC, j2."postId" ASC), \'[]\') FROM "Like" AS j2 WHERE j2."postId" = j1."id")) AS e, ' +
      'row_number() OVER (ORDER BY j1."views" DESC, j1."id" ASC) AS n FROM "blog"."Post" AS j1 ' +
      `WHERE j1."authorId" = t0."id" AND j1."title" LIKE $1 ESCAPE '!' ORDER BY j1."views" DESC, j1."id" ASC ` +
      'LIMIT $2 OFFSET $3) AS j1s)::text AS "r0", ' +
      '(SELECT json_build_array(j3."bio"::text) FROM "Profile" AS j3 WHERE j3."userId" = t0."id" ' +
      'ORDER BY j3."id" ASC LIMIT 1)::text AS "r1" ' +
      'FROM "User" AS t0 WHERE t0."name" = $4 ORDER BY t0."id" ASC LIMIT $5',
  );
  assert.deepEqual(params, [{ Text: `%${hostile}%` }, { Int: 2n }, { Int: 1n }, { Text: hostile }, { Int: 3n }]);
});

test("without textReader an include reads one statement per level in one snapshot", async () => {
  const fake = new Fake();
  const plain: Executor = { execute: (t, o, i) => fake.execute(t, o) };
  await new Orm(plain, SCHEMA).findMany("User", { include: { posts: { include: { likes: true } } } });
  // No parents, so no child statement.
  assert.deepEqual(fake.log.map((op) => (typeof op === "string" ? op : "Sql")), ["Begin", "Sql", "Rollback"]);
});

const url = process.env.UDB_PG_URL;
const skip = !url && "set UDB_PG_URL";
const suffix = () => `${process.pid}_${Date.now() % 100000}`;

/** The same Orm without `textReader`: the plan a backend without it reads. Inside a transaction
 *  pass `open`, so it runs there instead of beginning one; PostgreSQL ignores the id. */
function batched(orm: Orm, open = false): Orm {
  const client = orm.client;
  return new Orm({ execute: (t, o, i) => client.execute(t, o, i) }, orm.schema, open ? 1 : null);
}

test("joined and batched reads give identical records, in one statement against six", { skip }, async () => {
  const id = suffix();
  const setup = await adapter(url!);
  await create(setup, id);
  const wire = counting(await adapter(url!));
  const db = await connect(wire, schema(id));
  try {
    await fill(setup, id, 4, 3, 2);
    const tree = {
      orderBy: { id: "asc" },
      include: {
        orders: { orderBy: { total: "desc" }, include: { items: { orderBy: { qty: "asc" } } } },
        card: true,
      },
    };
    // The first read also looks up type OIDs the runtime does not know, once per connection.
    await db.findMany("Customer", tree);
    wire.log.length = 0;
    const joined = await db.findMany("Customer", tree);
    assert.equal(wire.log.length, 1, "a nested include is one statement and one round trip");
    const old = batched(db);
    await old.findMany("Customer", tree);
    wire.log.length = 0;
    const plain = await old.findMany("Customer", tree);
    assert.deepEqual(wire.log.map((s) => s.split(" ")[0]), ["BEGIN", "SELECT", "SELECT", "SELECT", "SELECT", "ROLLBACK"]);
    assert.deepEqual(joined, plain, "every value decodes to the same type and value");

    // Exact values through the JSON layer: 64-bit integers, decimals, microseconds, bytes,
    // arrays with quotes and braces, JSON with big integers, NULLs and booleans.
    const one = joined[0];
    assert.equal(one.id, 1n);
    assert.equal(one.email, "c1@x");
    assert.deepEqual(one.tags, ["t1", 'a"b,{c}']);
    assert.deepEqual(one.meta, { n: 9007199254740993n, c: 1 });
    assert.equal(one.joined, 1704070800123456n);
    assert.deepEqual(one.photo, Uint8Array.from([0, 255]));
    assert.deepEqual(one.card, { id: 1n, customerId: 1n, number: "4242" });
    assert.deepEqual(one.orders.map((o: any) => o.total), [
      { coefficient: 731n, scale: 1 },
      { coefficient: 462n, scale: 1 },
      { coefficient: 193n, scale: 1 },
    ]);
    assert.deepEqual(one.orders[0].items.map((i: any) => [i.qty, i.flags, i.weight]), [[2n, [false, true], null], [4n, [true, true], 0.6666666666666666]]);
    // Empty and null relations.
    assert.deepEqual(joined[3].orders, []);
    assert.equal(joined[1].card, null);
    assert.equal(joined[1].email, null);

    // A to-one include from the owning side, and findUnique.
    wire.log.length = 0;
    const order = await db.findUnique("Order", { where: { id: 2 }, include: { customer: { select: { name: true } } } });
    assert.equal(wire.log.length, 1);
    assert.deepEqual(order.customer, { name: "customer 1" });
  } finally {
    (db.client as { close?(): void }).close?.();
    await drop(setup, id);
    await setup.close();
  }
});

test("include honours select, where, orderBy, take and skip inside the statement", { skip }, async () => {
  const id = suffix();
  const setup = await adapter(url!);
  await create(setup, id);
  const db = await connect(await adapter(url!), schema(id));
  try {
    await fill(setup, id, 3, 6, 3);
    const tree = {
      where: { id: { in: [1, 2] } },
      select: { name: true },
      include: {
        orders: {
          where: { paid: true },
          orderBy: [{ total: "desc" }],
          take: 2,
          skip: 1,
          select: { id: true, total: true },
          include: { items: { orderBy: { id: "desc" }, take: 1, select: { sku: true } } },
        },
        card: { select: { number: true } },
      },
    };
    const joined = await db.findMany("Customer", tree);
    assert.deepEqual(joined, await batched(db).findMany("Customer", tree));
    // Only the selected fields, at every level.
    assert.deepEqual(Object.keys(joined[0]).sort(), ["card", "name", "orders"]);
    assert.deepEqual(Object.keys(joined[0].orders[0]).sort(), ["id", "items", "total"]);
    assert.deepEqual(Object.keys(joined[0].orders[0].items[0]), ["sku"]);
    // Paid orders of customer 1 are 2, 4, 6 with totals 46.2, 92.4, 38.6: skip one, take two.
    assert.deepEqual(joined[0].orders.map((o: any) => o.id), [2n, 6n]);
    assert.deepEqual(joined[0].orders[0].items, [{ sku: "sku-2-3" }]);
    assert.deepEqual(joined[0].card, { number: "4242" });
    assert.equal(joined[1].card, null);
    // take: 0 is an empty list, not every row.
    const none = await db.findMany("Customer", { where: { id: 1 }, include: { orders: { take: 0 } } });
    assert.deepEqual(none[0].orders, []);
  } finally {
    (db.client as { close?(): void }).close?.();
    await drop(setup, id);
    await setup.close();
  }
});

test("row security still decides which included rows a role sees under as", { skip }, async () => {
  const id = suffix();
  const role = `inc_reader_${id}`;
  const t = names(id);
  const setup = await adapter(url!);
  const sql = (text: string) => setup.query(text, []);
  await create(setup, id);
  try {
    await fill(setup, id, 3, 2, 1);
    await sql(`CREATE ROLE "${role}" NOLOGIN`);
    await sql(`GRANT "${role}" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE`);
    for (const table of Object.values(t)) await sql(`GRANT SELECT ON "${table}" TO "${role}"`);
    for (const table of [t.order, t.item]) {
      await sql(`ALTER TABLE "${table}" ENABLE ROW LEVEL SECURITY`);
    }
    const mine = `NULLIF(pg_catalog.current_setting('udb.customerid', TRUE), '')::bigint`;
    await sql(`CREATE POLICY own ON "${t.order}" FOR SELECT TO "${role}" USING ("customerId" = ${mine})`);
    await sql(`CREATE POLICY own ON "${t.item}" FOR SELECT TO "${role}" USING (sku LIKE 'sku-1-%')`);
    const db = await connect(await adapter(url!), schema(id, [role]));
    try {
      const tree = { orderBy: { id: "asc" }, include: { orders: { include: { items: true } } } };
      const seen = await db.as({ role, customerId: 1 }, (tx) => tx.findMany("Customer", tree));
      assert.deepEqual(seen.map((c: any) => c.orders.map((o: any) => o.id)), [[1n, 2n], [], []]);
      assert.deepEqual(seen[0].orders.map((o: any) => o.items.map((i: any) => i.sku)), [["sku-1-1"], []]);
      // The same through the batched plan, and the owner outside `as` sees every row.
      assert.deepEqual(seen, await db.as({ role, customerId: 1 }, (tx) => batched(tx, true).findMany("Customer", tree)));
      const all = await db.findMany("Customer", tree);
      assert.deepEqual(all.map((c: any) => c.orders.length), [2, 2, 0]);
    } finally {
      (db.client as { close?(): void }).close?.();
    }
  } finally {
    await drop(setup, id);
    await sql(`DROP ROLE IF EXISTS "${role}"`);
    await setup.close();
  }
});
