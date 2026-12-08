// Run with `node --test`. The end-to-end part needs a server whose schema is
// crates/db-orm/src/shop.udb and UNIFIED_DB_CLIENT set to its client.json; the Rust test
// `the_typescript_client_works_over_the_native_protocol` arranges exactly that.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import net from "node:net";
import { test } from "node:test";
import { Orm, UnifiedDbError, decode, encode, parse, stringify } from "../runtime/orm.ts";
import type { Executor } from "../runtime/orm.ts";
import { Client, connect as nativeConnect } from "../runtime/native.ts";
import { SCHEMA, UnifiedDb, createClient } from "./unified_db.ts";
import { adapter, adapterName } from "./adapter.ts";

/** Answers like a server with no rows, and records what it was asked. */
class Fake implements Executor {
  log: { transaction: unknown; operation: any; id?: string }[] = [];
  failCommit = false;
  async execute(transaction: unknown, operation: any, id?: string): Promise<any> {
    this.log.push({ transaction, operation, id });
    if (operation === "Begin") return { Transaction: 7 };
    if (operation === "Rollback") return "Ok";
    if (operation === "Commit") {
      if (this.failCommit) throw new UnifiedDbError("Transport", "lost", id);
      return { Receipt: {} };
    }
    return { Rows: { columns: [], rows: [], affected: 0 } };
  }
  statements(): { query: string; params: unknown[] }[] {
    return this.log.filter((entry) => entry.operation?.Sql).map((entry) => entry.operation.Sql);
  }
  names(): string[] {
    return this.log.map((entry) => (typeof entry.operation === "string" ? entry.operation : "Sql"));
  }
}
const invalid = { code: "Invalid" };

test("integers beyond 2^53 survive the JSON layer exactly", () => {
  const text = '{"big":12345678901234567890,"small":5,"float":1.5,"huge":1e30}';
  const value = parse(text);
  assert.equal(value.big, 12345678901234567890n);
  assert.equal(value.small, 5);
  assert.equal(value.float, 1.5);
  assert.equal(value.huge, 1e30);
  assert.equal(stringify({ Int: 9007199254740993n }), '{"Int":9007199254740993}');
  assert.equal(stringify(parse(text)), '{"big":12345678901234567890,"small":5,"float":1.5,"huge":1e+30}');
  assert.throws(() => stringify({ Float: Infinity }), invalid);
});

test("values round trip through their wire form, and mismatches are rejected", () => {
  const uuid = "00112233-4455-4677-8899-aabbccddeeff";
  const cases: [Parameters<typeof encode>[0], unknown, unknown][] = [
    ["Bool", true, { Bool: true }],
    ["Int", 9007199254740993n, { Int: 9007199254740993n }],
    ["Float", 1.5, { Float: 1.5 }],
    ["Text", "a", { Text: "a" }],
    [{ Enum: "Role" }, "ADMIN", { Text: "ADMIN" }],
    ["Bytes", Uint8Array.of(0, 255), { Bytes: [0, 255] }],
    ["Uuid", uuid, { Uuid: [0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x46, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff] }],
    ["Timestamp", 1_700_000_000_000_001n, { Timestamp: 1_700_000_000_000_001n }],
    ["Date", 19000, { Date: 19000 }],
    ["Time", 1n, { Time: 1n }],
    ["Interval", { months: 1, micros: 2n }, { Interval: { months: 1, micros: 2n } }],
    [{ Decimal: {} }, { coefficient: 12345n, scale: 2 }, { Decimal: { coefficient: 12345n, scale: 2 } }],
    ["Json", { a: [1, null] }, { Json: { a: [1, null] } }],
    // A declared type, or a list of one, is one JSON column.
    [{ Composite: "Geo" }, { lat: 1, lon: 2 }, { Json: { lat: 1, lon: 2 } }],
    [{ Array: { Composite: "Geo" } }, [{ lat: 1, lon: 2 }], { Json: [{ lat: 1, lon: 2 }] }],
    [{ Array: "Int" }, [1n, 2n], { Array: [{ Int: 1n }, { Int: 2n }] }],
  ];
  for (const [type, value, wire] of cases) {
    assert.deepEqual(encode(type, value), wire);
    // What the server sends back is the same text, read by the lossless parser.
    assert.deepEqual(decode(parse(stringify(wire))), value);
  }
  assert.deepEqual(encode("Int", 5), { Int: 5n });
  assert.deepEqual(encode("Timestamp", new Date(1500)), { Timestamp: 1_500_000n });
  // A precision travels as its base type; the database rounds.
  assert.deepEqual(encode({ TimestampP: 3 }, new Date(1500)), { Timestamp: 1_500_000n });
  assert.deepEqual(encode({ TimeP: 0 }, 5), { Time: 5n });
  assert.equal(encode("Text", null), "Null");
  assert.equal(decode("Null"), null);
  for (const [type, value] of [
    ["Int", 1.5],
    ["Int", "1"],
    ["Int", 2n ** 63n],
    ["Float", NaN],
    ["Text", 1],
    ["Uuid", "nope"],
    ["Bool", 1],
    [{ Array: "Int" }, 1],
  ] as const) {
    assert.throws(() => encode(type, value), invalid, `${JSON.stringify(type)} accepted ${String(value)}`);
  }
});

test("conditions become parameterized SQL; user text never enters the statement", async () => {
  const fake = new Fake();
  const db = new UnifiedDb(new Orm(fake, SCHEMA));
  const hostile = `50%_!"'; DROP TABLE "User"; --`;
  await db.user.findMany({
    where: {
      age: { gte: 18, not: null },
      role: { in: ["ADMIN"] },
      OR: [{ email: { contains: hostile, mode: "insensitive" } }, { managerId: null }],
      posts: { some: { title: hostile, likes: { none: { stars: { lt: 3 } } } } },
      NOT: { profile: { is: {} } },
    },
    orderBy: { email: "desc" },
    take: 5,
    skip: 10,
  });
  const [{ query, params }] = fake.statements();
  assert.equal(
    query,
    'SELECT t0."id", t0."email", t0."name", t0."role", t0."age", t0."createdAt", t0."managerId", t0."meta" FROM "User" AS t0 ' +
      'WHERE (t0."age" >= $1 AND t0."age" IS NOT NULL AND t0."role" IN ($2) ' +
      `AND (t0."email" ILIKE $3 ESCAPE '!' OR t0."managerId" IS NULL) ` +
      'AND EXISTS (SELECT t1."id" FROM "blog"."Post" AS t1 WHERE t1."authorId" = t0."id" AND (t1."title" = $4 ' +
      'AND NOT EXISTS (SELECT t2."userId" FROM "Like" AS t2 WHERE t2."postId" = t1."id" AND t2."stars" < $5))) ' +
      'AND NOT (EXISTS (SELECT t1."id" FROM "Profile" AS t1 WHERE t1."userId" = t0."id" AND 1 = 1))) ' +
      'ORDER BY t0."email" DESC, t0."id" ASC LIMIT 5 OFFSET 10',
  );
  assert.deepEqual(params, [
    { Int: 18n },
    { Text: "ADMIN" },
    { Text: `%50!%!_!!"'; DROP TABLE "User"; --%` },
    { Text: hostile },
    { Int: 3n },
  ]);
  assert.deepEqual(fake.names(), ["Sql"], "a read without include is one statement, no transaction");
});

test("members of a declared type are filtered through a path the schema declares", async () => {
  const fake = new Fake();
  const db = new UnifiedDb(new Orm(fake, SCHEMA));
  await db.profile.findMany({
    where: { contact: { member: { phone: "555", visits: { gt: 2 }, vip: null, home: { lat: { gte: 48.5 } } } } },
  });
  const { query, params } = fake.statements()[0];
  assert.ok(
    query.endsWith(
      `WHERE (JSON_VALUE(t0."contact", '$.phone' RETURNING TEXT) = $1 ` +
        `AND JSON_VALUE(t0."contact", '$.visits' RETURNING INTEGER) > $2 ` +
        `AND JSON_VALUE(t0."contact", '$.vip' RETURNING BOOLEAN) IS NULL ` +
        `AND CAST(JSON_VALUE(t0."contact", '$.home.lat') AS DOUBLE) >= $3) ORDER BY t0."id" ASC`,
    ),
    query,
  );
  assert.deepEqual(params, [{ Text: "555" }, { Int: 2n }, { Float: 48.5 }]);
  const orm = new Orm(fake, SCHEMA);
  for (const member of [{ "nope' OR 1=1 --": 1 }, { tags: ["a"] }, { phone: { near: "5" } }, { home: 1 }]) {
    await assert.rejects(orm.findMany("Profile", { where: { contact: { member } } }), invalid, JSON.stringify(member));
  }
  await assert.rejects(orm.findMany("User", { where: { meta: { member: { a: 1 } } } }), invalid);
});

test("requests that do not fit the schema are rejected before anything is sent", async () => {
  const fake = new Fake();
  const orm = new Orm(fake, SCHEMA);
  const rejected: [string, () => Promise<unknown>][] = [
    ["unknown model", () => orm.findMany("Nope")],
    ["unknown field", () => orm.findMany("User", { where: { nope: 1 } })],
    ["unknown operator", () => orm.findMany("User", { where: { age: { near: 1 } } })],
    ["inherited operator name", () => orm.findMany("User", { where: { age: { constructor: 1 } } })],
    ["unknown option", () => orm.findMany("User", { wher: {} })],
    ["unknown order field", () => orm.findMany("User", { orderBy: { nope: "asc" } })],
    ["order direction", () => orm.findMany("User", { orderBy: { email: "asc; DROP" } })],
    ["fractional take", () => orm.findMany("User", { take: 1.5 })],
    ["text as take", () => orm.findMany("User", { take: "1; DROP" })],
    ["negative skip", () => orm.findMany("User", { skip: -1 })],
    ["wrong value type", () => orm.findMany("User", { where: { age: "18" } })],
    ["comparison with null", () => orm.findMany("User", { where: { age: { lt: null } } })],
    ["non-unique key", () => orm.findUnique("User", { where: { name: "Ann" } })],
    ["cursor without key order", () => orm.findMany("User", { cursor: { id: "00112233-4455-4677-8899-aabbccddeeff" }, orderBy: { email: "asc" } })],
    ["missing required field", () => orm.create("User", { data: { email: "a@x" } })],
    ["unknown nested verb", () => orm.create("User", { data: { email: "a@x", name: "A", posts: { set: [] } } })],
  ];
  for (const [what, attempt] of rejected) {
    await assert.rejects(attempt, invalid, what);
  }
  assert.deepEqual(fake.statements(), []);
  assert.throws(() => new Orm(fake, { enums: [], models: [{ ...parse(SCHEMA).models[0], fields: [{ name: "toString", kind: {} }] }] }), invalid);
});

test("a failed transaction rolls back, and a lost commit is reported, never retried", async () => {
  const fake = new Fake();
  const db = new UnifiedDb(new Orm(fake, SCHEMA));
  await assert.rejects(
    db.transaction(async (tx) => {
      await tx.post.deleteMany();
      throw new Error("stop");
    }),
    /stop/,
  );
  assert.deepEqual(fake.names(), ["Begin", "Sql", "Rollback"]);
  assert.ok(fake.log.slice(1).every((entry) => entry.transaction === 7));

  // Operations started together run one after another, each in its own transaction.
  fake.log = [];
  await Promise.all([db.post.deleteMany(), db.post.deleteMany()]);
  assert.deepEqual(fake.names(), ["Begin", "Sql", "Commit", "Begin", "Sql", "Commit"]);

  fake.log = [];
  fake.failCommit = true;
  const lost = await db.post.deleteMany().then(
    () => assert.fail("the commit outcome is unknown"),
    (error: UnifiedDbError) => error,
  );
  assert.equal(lost.code, "CommitUnknown");
  assert.equal(lost.requestId, fake.log.at(-1)?.id);
  assert.deepEqual(fake.names(), ["Begin", "Sql", "Commit"]);
});

const config = process.env.UNIFIED_DB_CLIENT;
// The same calls run on PostgreSQL when UDB_PG_URL names an empty database that `udb push`
// gave crates/db-orm/src/shop.udb. The driver is loaded only then, so the native
// protocol tests need no installed packages.
const postgres = process.env.UDB_PG_URL;
const backend = config ? "the native protocol" : `PostgreSQL through ${adapterName}`;
test(`the generated client works over ${backend}`, { skip: !config && !postgres && "set UNIFIED_DB_CLIENT or UDB_PG_URL" }, async () => {
  const db = config ? new UnifiedDb(await nativeConnect(config, SCHEMA)) : await createClient(adapter(postgres!));
  try {
    // Client-side defaults, nested creates and exact 64-bit integers.
    const big = 2n ** 53n + 1n;
    const ann = await db.user.create({
      data: {
        email: "ann@x",
        name: "Ann",
        age: 30,
        meta: { theme: "dark", n: 1 },
        posts: { create: [{ id: 1, title: "native protocol", views: big }, { id: 2, title: "second" }] },
        profile: { create: { id: 1, bio: "hello" } },
      },
      include: { posts: { orderBy: { id: "desc" } }, profile: true },
    });
    assert.match(ann.id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    assert.equal(ann.role, "MEMBER");
    assert.equal(ann.age, 30n);
    assert.equal(typeof ann.createdAt, "bigint");
    assert.deepEqual(ann.meta, { theme: "dark", n: 1 });
    assert.deepEqual(ann.posts?.map((p) => [p.id, p.views, p.published, p.authorId]), [
      [2n, 0n, false, ann.id],
      [1n, big, false, ann.id],
    ]);
    assert.equal(ann.profile?.bio, "hello");

    const bob = await db.user.create({
      data: { email: "bob@x", name: "Bob", role: "ADMIN", manager: { connect: { email: "ann@x" } } },
      include: { manager: true },
    });
    assert.equal(bob.manager?.id, ann.id);
    assert.equal(bob.age, null);

    // Relation conditions, text matching, ordering and per-parent slices.
    const authors = await db.user.findMany({
      where: { posts: { some: { title: { contains: "SECOND", mode: "insensitive" } } } },
      include: { posts: { orderBy: { id: "asc" }, take: 1 }, reports: true },
    });
    assert.deepEqual(authors.map((u) => u.email), ["ann@x"]);
    assert.deepEqual(authors[0].posts?.map((p) => p.id), [1n]);
    assert.deepEqual(authors[0].reports?.map((u) => u.email), ["bob@x"]);
    assert.deepEqual((await db.user.findMany({ where: { posts: { none: {} } } })).map((u) => u.email), ["bob@x"]);
    assert.deepEqual((await db.user.findMany({ where: { manager: { is: { email: "ann@x" } } } })).map((u) => u.email), ["bob@x"]);
    assert.equal(await db.user.findUnique({ where: { email: "nobody@x" } }), null);

    // Cursor paging by primary key.
    await db.post.createMany({ data: [3, 4, 5].map((id) => ({ id, title: `post ${id}`, authorId: bob.id })) });
    const page = await db.post.findMany({ cursor: { id: 3 }, orderBy: { id: "asc" }, take: 2 });
    assert.deepEqual(page.map((p) => p.id), [3n, 4n]);

    // Bulk writes, aggregates and grouping.
    assert.equal(await db.post.updateMany({ where: { author: { is: { email: "bob@x" } } }, data: { views: 7 } }), 3);
    assert.equal(await db.post.count({ where: { views: 7 } }), 3);
    const totals = await db.post.aggregate({ where: { authorId: bob.id }, count: true, sum: ["views"], max: ["id"] });
    assert.deepEqual(totals, { by: {}, count: 3, sum: { views: 21n }, max: { id: 5n } });
    const groups = await db.post.groupBy({ by: ["views"], where: { views: { lte: 7 } }, count: true });
    assert.deepEqual(groups, [
      { by: { views: 0n }, count: 1 },
      { by: { views: 7n }, count: 3 },
    ]);

    // Update with nested writes, upsert, and typed unique keys.
    const moved = await db.user.update({
      where: { email: "bob@x" },
      data: { name: "Robert", manager: { disconnect: true }, posts: { delete: { id: 5 } } },
      include: { posts: true },
    });
    assert.equal(moved.managerId, null);
    assert.deepEqual(moved.posts?.map((p) => p.id), [3n, 4n]);
    for (const name of ["Cy", "Cyrus"]) {
      const cy = await db.user.upsert({ where: { email: "cy@x" }, create: { email: "cy@x", name }, update: { name } });
      assert.equal(cy.name, name);
    }
    assert.equal(await db.user.count(), 3);
    await db.like.create({ data: { stars: 5, user: { connect: { id: bob.id } }, post: { connect: { id: 1 } } } });
    assert.equal((await db.like.findUnique({ where: { userId: bob.id, postId: 1 } }))?.stars, 5n);

    // Graph traversal, text search and JSON path patch.
    await db.follows.create({ data: { followerId: ann.id, followeeId: bob.id } });
    const followed = await db.follows.traverse<{ email: string }>([ann.id], { hops: 1 });
    assert.deepEqual(followed.map((u) => u.email), ["bob@x"]);
    const followers = await db.follows.traverse<{ email: string }>([bob.id], { hops: 1, inbound: true });
    assert.deepEqual(followers.map((u) => u.email), ["ann@x"]);
    // The same walks through User's traversal fields, typed as User.
    const following: { email: string }[] = await db.user.reach("following", [ann.id], { hops: 1 });
    assert.deepEqual(following.map((u) => u.email), ["bob@x"]);
    assert.deepEqual((await db.user.reach("followers", [bob.id], { hops: 1 })).map((u) => u.email), ["ann@x"]);
    await assert.rejects(async () => db.orm.reach("User", "posts", [ann.id], { hops: 1 }), /not a traversal field/);
    const hits = await db.post.search("post_text", "protocol", 5);
    assert.deepEqual(hits.map((hit) => hit.record.id), [1n]);
    assert.ok(hits[0].score > 0);
    await db.user.patchJson({ email: "ann@x" }, "meta", "$.theme", "light");
    assert.deepEqual((await db.user.findUnique({ where: { id: ann.id } }))?.meta, { theme: "light", n: 1 });

    // A declared type is an interface here; the database checks the shape.
    const contact = { tags: ["home"], spots: [{ lat: 1.5, lon: -2 }], visits: 3, role: "ADMIN" as const };
    const profile = await db.profile.update({ where: { id: 1 }, data: { contact, places: [{ lat: 0, lon: 3 }] } });
    assert.deepEqual(profile.contact, contact);
    assert.deepEqual(profile.places, [{ lat: 0, lon: 3 }]);
    await assert.rejects(db.profile.update({ where: { id: 1 }, data: { contact: { tags: [] } as any } }));
    const member = async (m: object) => (await db.profile.findMany({ where: { contact: { member: m } } })).map((p) => p.id);
    assert.deepEqual(await member({ role: "ADMIN", visits: { gte: 3 } }), [1n]);
    assert.deepEqual(await member({ visits: { gt: 3 } }), []);
    assert.deepEqual(await member({ phone: null }), [1n]);

    // A failed transaction leaves no rows, the database's error is reported by name,
    // and the connection stays usable.
    const failed = await db
      .transaction(async (tx) => {
        await tx.user.create({ data: { email: "dee@x", name: "Dee" } });
        await tx.user.create({ data: { email: "ann@x", name: "Duplicate" } });
      })
      .then(
        () => assert.fail("the duplicate email must be refused"),
        (error: UnifiedDbError) => error,
      );
    assert.equal(failed.code, "Constraint");
    assert.equal(await db.user.count({ where: { email: "dee@x" } }), 0);
    await db.transaction(async (tx) => {
      await tx.user.create({ data: { email: "dee@x", name: "Dee" } });
      assert.equal(await tx.user.count(), 4);
    });
    assert.equal(await db.user.count(), 4);

    // Concurrent calls on one client do not interleave their transactions.
    const created = await Promise.all([6, 7, 8].map((id) => db.post.create({ data: { id, title: `p${id}`, authorId: ann.id } })));
    assert.deepEqual(created.map((p) => p.id), [6n, 7n, 8n]);

    // Deleting returns the record; the cascade removes what pointed at it.
    assert.equal((await db.user.delete({ where: { email: "bob@x" } })).name, "Robert");
    assert.equal(await db.post.count({ where: { id: { in: [3, 4] } } }), 0);
    assert.equal(await db.like.count(), 0);

    // Raw SQL sees the same rows, with exact integers.
    const raw = await db.orm.queryRaw('SELECT "views" FROM "blog"."Post" WHERE "id" = $1', [{ Int: 1 }]);
    assert.deepEqual(raw, { columns: ["views"], rows: [[big]] });
  } finally {
    db.close();
  }
});

// A relay forwards each request, waits for the server's reply (so the request has taken effect),
// then discards the reply and drops the connection.
test("a lost reply is settled without applying a write twice", { skip: !config && "set UNIFIED_DB_CLIENT" }, async () => {
  const options = JSON.parse(readFileSync(config!, "utf8"));
  const at = options.address.lastIndexOf(":");
  let lose = false;
  const relay = net.createServer((client) => {
    const upstream = net.connect(Number(options.address.slice(at + 1)), options.address.slice(0, at));
    client.pipe(upstream);
    upstream.on("data", (chunk) => {
      if (!lose) return void client.write(chunk);
      lose = false;
      client.destroy();
    });
    client.on("error", () => {}).on("close", () => upstream.destroy());
    upstream.on("error", () => {}).on("close", () => client.destroy());
  });
  await new Promise<void>((resolve) => relay.listen(0, "127.0.0.1", resolve));
  const address = `127.0.0.1:${(relay.address() as net.AddressInfo).port}`;
  const client = await Client.connect({ ...options, address });
  const direct = await Client.connect(options);
  const sql = (query: string) => ({ Sql: { query, params: [] } });
  const insert = (id: number) => sql(`INSERT INTO retry_probe (id) VALUES (${id})`);
  try {
    await client.execute(null, sql("CREATE TABLE retry_probe (id INTEGER PRIMARY KEY)"));

    // Outside a transaction: resent under the same ID. A second application would fail the key.
    lose = true;
    const written = await client.execute(null, insert(1), "ts-retry-write");
    assert.equal(lose, false, "the reply was not lost");
    assert.deepEqual(written.Receipt, await direct.outcome("ts-retry-write"));

    // A lost commit is reconciled by its receipt.
    const transaction = (await client.execute(null, "Begin")).Transaction;
    await client.execute(transaction, insert(2));
    lose = true;
    const committed = await client.execute(transaction, "Commit", "ts-retry-commit");
    assert.equal(lose, false, "the reply was not lost");
    assert.deepEqual(committed.Receipt, await direct.outcome("ts-retry-commit"));

    // With a transaction open nothing is resent: the outcome stays the caller's to reconcile.
    await client.execute(null, "Begin");
    lose = true;
    await assert.rejects(client.execute(null, insert(3), "ts-retry-open"), { code: "Transport", requestId: "ts-retry-open" });
    assert.ok(await direct.outcome("ts-retry-open"));

    const stored = await direct.execute(null, sql("SELECT id FROM retry_probe ORDER BY id"));
    assert.equal(stored.Rows.rows.length, 3);
  } finally {
    client.close();
    direct.close();
    relay.close();
  }
});
