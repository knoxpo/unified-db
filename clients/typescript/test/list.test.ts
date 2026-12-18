// Run with `node --test`. Array operators on list fields and HAVING on groups. The part on
// PostgreSQL needs UDB_PG_URL; it makes and drops its own table.
import assert from "node:assert/strict";
import { test } from "node:test";
import { Orm } from "../runtime/orm.ts";
import type { Executor } from "../runtime/orm.ts";
import { connect } from "../runtime/postgres.ts";
import { SCHEMA, UnifiedDb } from "./unified_db.ts";
import { adapter } from "./adapter.ts";

/** Answers like a server with no rows, and records the statements it was sent. */
class Fake implements Executor {
  sent: { query: string; params: unknown[] }[] = [];
  async execute(_transaction: unknown, operation: any): Promise<any> {
    if (operation === "Begin") return { Transaction: 1 };
    if (operation === "Commit") return { Receipt: {} };
    if (operation?.Sql) this.sent.push(operation.Sql);
    return { Rows: { columns: [], rows: [], affected: 0 } };
  }
}
const invalid = { code: "Invalid" };

/** A model with lists stored as PostgreSQL arrays, as the schema model describes it. */
function schema(table: string) {
  const scalar = (name: string, ty: unknown, nullable = false) => ({
    name,
    kind: { Scalar: { column: name, ty, nullable, default: null, was: null } },
  });
  const note = {
    name: "Note",
    table,
    namespace: "public",
    storage: "Durable",
    was: null,
    fields: [scalar("id", "Int"), scalar("tags", { Array: "Text" }, true), scalar("scores", { Array: "Int" }), scalar("grid", { Array: { Array: "Int" } }, true)],
    primary_key: ["id"],
    unique: [],
    indexes: [],
    json_indexes: [],
    search: [],
    edge: null,
  };
  return { enums: [], models: [note] };
}

test("list operators are PostgreSQL's array operators, with the values as parameters", async () => {
  const fake = new Fake();
  const orm = new Orm(fake, schema("notes") as any);
  await orm.findMany("Note", {
    where: { tags: { has: "a", hasSome: ["b", "c"], hasEvery: [], isEmpty: false }, scores: { isEmpty: true } },
  });
  const { query, params } = fake.sent[0];
  assert.ok(
    query.includes(
      `WHERE (t0."tags" @> $1 AND t0."tags" && $2 AND t0."tags" @> $3 AND t0."tags" <> '{}' AND t0."scores" = '{}')`,
    ),
    query,
  );
  assert.deepEqual(params, [{ Array: [{ Text: "a" }] }, { Array: [{ Text: "b" }, { Text: "c" }] }, { Array: [] }]);
  // Each operator takes its own shape, only on a list of scalars, never a list of lists or
  // of a declared type (one JSON value), and never null inside.
  const shop = new Orm(fake, SCHEMA);
  for (const [what, attempt] of [
    ["has on text", () => orm.findMany("Note", { where: { id: { has: 1 } } })],
    ["list of lists", () => orm.findMany("Note", { where: { grid: { has: [1] } } })],
    ["list of a declared type", () => shop.findMany("Profile", { where: { places: { has: { lat: 1, lon: 2 } } } })],
    ["has null", () => orm.findMany("Note", { where: { tags: { has: null } } })],
    ["hasSome not a list", () => orm.findMany("Note", { where: { tags: { hasSome: "a" } } })],
    ["null inside hasEvery", () => orm.findMany("Note", { where: { tags: { hasEvery: ["a", null] } } })],
    ["isEmpty not a boolean", () => orm.findMany("Note", { where: { tags: { isEmpty: "yes" } } })],
    ["wrong element type", () => orm.findMany("Note", { where: { scores: { has: "1" } } })],
  ] as [string, () => Promise<unknown>][]) {
    await assert.rejects(attempt, invalid, what);
  }
  assert.equal(fake.sent.length, 1);
});

test("groupBy having is a condition over the aggregates, with the values as parameters", async () => {
  const fake = new Fake();
  const db = new UnifiedDb(new Orm(fake, SCHEMA));
  await db.post.groupBy({
    by: ["authorId"],
    where: { published: true },
    count: true,
    having: { sum: { views: { gt: 10 } }, OR: [{ count: { gte: 2 } }, { avg: { views: 1.5 } }], NOT: { max: { title: null } } },
  });
  const { query, params } = fake.sent[0];
  assert.ok(
    query.endsWith(
      `WHERE t0."published" = $1 GROUP BY t0."authorId" HAVING (SUM(t0."views") > $2 AND ((COUNT(*) >= $3) OR (AVG(t0."views") = $4)) ` +
        `AND NOT (MAX(t0."title") IS NULL)) ORDER BY t0."authorId"`,
    ),
    query,
  );
  assert.deepEqual(params, [{ Bool: true }, { Int: 10n }, { Int: 2n }, { Float: 1.5 }]);
  const orm = new Orm(fake, SCHEMA);
  for (const having of [{ total: 1 }, { sum: { nope: 1 } }, { count: { near: 1 } }, { sum: { views: { lt: null } } }, { OR: {} }, 1]) {
    await assert.rejects(orm.groupBy("Post", { by: ["authorId"], having }), invalid, JSON.stringify(having));
  }
  // aggregate takes no having: it is one row over every match.
  await assert.rejects(orm.aggregate("Post", { count: true, having: {} }), invalid);
  assert.equal(fake.sent.length, 1);
});

const url = process.env.UDB_PG_URL;
test("list operators select rows on PostgreSQL", { skip: !url && "set UDB_PG_URL" }, async () => {
  const table = `notes_${process.pid}_${Date.now() % 100000}`;
  const setup = await adapter(url!);
  const sql = (text: string) => setup.query(text, []);
  await sql(`CREATE TABLE "${table}" (id bigint PRIMARY KEY, tags text[], scores bigint[] NOT NULL, grid bigint[][])`);
  try {
    const db = await connect(await adapter(url!), schema(table) as any);
    try {
      const rows: [number, string[] | null, bigint[]][] = [
        [1, ["red", "blue"], [3n, 1n]],
        [2, ["blue"], [2n]],
        [3, [], []],
        [4, null, [9007199254740993n]],
      ];
      for (const [id, tags, scores] of rows) await db.create("Note", { data: { id, tags, scores } });
      const ids = async (where: object) =>
        (await db.findMany("Note", { where, orderBy: { id: "asc" } })).map((n: { id: bigint }) => Number(n.id));
      assert.deepEqual(await ids({ tags: { has: "blue" } }), [1, 2]);
      assert.deepEqual(await ids({ tags: { hasSome: ["red", "green"] } }), [1]);
      assert.deepEqual(await ids({ tags: { hasSome: [] } }), []);
      assert.deepEqual(await ids({ tags: { hasEvery: ["blue", "red"] } }), [1]);
      // Every list holds every one of none; a NULL list is no list.
      assert.deepEqual(await ids({ tags: { hasEvery: [] } }), [1, 2, 3]);
      assert.deepEqual(await ids({ tags: { isEmpty: true } }), [3]);
      assert.deepEqual(await ids({ tags: { isEmpty: false } }), [1, 2]);
      assert.deepEqual(await ids({ scores: { has: 9007199254740993n } }), [4]);
      assert.deepEqual(await ids({ scores: { hasSome: [1, 2] }, NOT: { tags: { has: "red" } } }), [2]);
      assert.deepEqual(await ids({ tags: { equals: null } }), [4]);
    } finally {
      (db.client as { close?(): void }).close?.();
    }
  } finally {
    await sql(`DROP TABLE IF EXISTS "${table}"`);
    await setup.close();
  }
});
