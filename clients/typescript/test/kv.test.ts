// The client of a redis datasource, generated from test/kv/cache.udb. The client holds no
// storage logic: each call is one FCALL of the library `udb push` loads. What it sends is
// checked over a recorder; what the server then does is checked over a real Redis when
// UDB_REDIS_URL names one (its database 10, which must be empty) and `udb` is built.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import type { RedisAdapter } from "../runtime/kv.ts";
import { createClient, forget, mark, visits } from "./kv/unified_db_cache.ts";
import { createClient as createBoth } from "./kv/unified_db.ts";
import { resp } from "./resp.ts";

/** Records every command and answers each FCALL with what `replies` holds for its function. */
function recorder(replies: Record<string, unknown> = {}): RedisAdapter & { log: string[][] } {
  const log: string[][] = [];
  return {
    log,
    async command(args) {
      log.push(args);
      const reply = replies[args[1]];
      if (reply instanceof Error) throw reply;
      return reply ?? null;
    },
    async multi() {
      throw new Error("the client sends no MULTI");
    },
    close() {},
  };
}

test("every call is one FCALL: the model, the shape of the call, then each value as it is stored", async () => {
  const redis = recorder({ udb_cache_find: [], udb_cache_count: 3, udb_cache_fn_visits: '{"Int":2}' });
  const db = await createClient(redis);
  await db.session.set({ token: "s1", customerId: 9007199254740993n, tier: "gold", tags: ["a"] });
  await db.session.get("s1");
  await db.member.get({ teamId: 1, userId: "u:1" });
  await db.visit.findMany({ where: { customerId: 7, at: { gte: 5n, lt: 9n } }, take: 2, desc: true });
  assert.equal(await db.visit.count({ where: { customerId: 7 } }), 3);
  await db.visit.update("00010203-0405-0607-0809-0a0b0c0d0e0f", { note: null });
  assert.equal(await visits(db, { customerId: 7 }), 2n);
  await db.visit.findMany({ where: { customerId: 7 }, skip: 4, take: 2 });
  redis.log.pop();
  const paged = recorder({ udb_cache_find: [[], "00ff"] });
  assert.deepEqual(await (await createClient(paged)).visit.findPage({ where: { customerId: 7 }, take: 2, after: "0a" }), { rows: [], next: "00ff" });
  assert.deepEqual(paged.log, [["FCALL", "udb_cache_find", "0", "Visit", '{"w":[["customerId","=="]],"take":2,"page":true}', '{"Int":7}', "0a"]]);
  const sent = redis.log.map((command) => command.map((arg) => arg.replace(/"rand":"[0-9a-f]{32}"/, '"rand":"…"')));
  assert.deepEqual(sent.slice(0, 6), [
    ["FCALL", "udb_cache_set", "0", "Session", '{"f":["token","customerId","tier","tags"],"rand":"…"}', '{"Text":"s1"}', '{"Int":9007199254740993}', '{"Text":"gold"}', '{"Array":[{"Text":"a"}]}'],
    ["FCALL", "udb_cache_get", "0", "Session", "{}", '{"Text":"s1"}'],
    ["FCALL", "udb_cache_get", "0", "Member", "{}", '{"Int":1}', '{"Text":"u:1"}'],
    ["FCALL", "udb_cache_find", "0", "Visit", '{"w":[["customerId","=="],["at",">="],["at","<"]],"take":2,"desc":true}', '{"Int":7}', '{"Timestamp":5}', '{"Timestamp":9}'],
    ["FCALL", "udb_cache_count", "0", "Visit", '{"w":[["customerId","=="]]}', '{"Int":7}'],
    ["FCALL", "udb_cache_update", "0", "Visit", '{"f":["note"]}', '{"Uuid":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]}', '"Null"'],
  ]);
  assert.deepEqual([sent[6][1], sent[6][4]], ["udb_cache_fn_visits", '{"Int":7}']);
  assert.match(redis.log[6][3], /^[0-9a-f]{32}$/);
});

test("a procedure whose loop has chunk is called again from where each call stopped, until none is answered", async () => {
  const log: string[][] = [];
  const stops = ["0a", "0b", null];
  const redis: RedisAdapter = {
    async command(args) {
      log.push(args);
      return stops.shift() ?? null;
    },
    async multi() {
      throw new Error("the client sends no MULTI");
    },
    close() {},
  };
  await mark(await createClient(redis), { customerId: 7, note: "seen" });
  assert.deepEqual(log.map((args) => [args[1], ...args.slice(4)]), [
    ["udb_cache_fn_mark", '{"Int":7}', '{"Text":"seen"}', ""],
    ["udb_cache_fn_mark", '{"Int":7}', '{"Text":"seen"}', "0a"],
    ["udb_cache_fn_mark", '{"Int":7}', '{"Text":"seen"}', "0b"],
  ]);
});

test("what the library would refuse for its type is refused before anything is sent", async () => {
  const redis = recorder();
  const db = await createClient(redis);
  const row = { token: "s1", customerId: 1, tier: "gold" as const, tags: ["a"] };
  const refused = [
    { ...row, tier: "platinum" },
    { ...row, customerId: undefined },
    { ...row, customerId: "1" },
    { ...row, token: null },
    { ...row, extra: 1 },
  ];
  for (const bad of refused) {
    await assert.rejects(db.session.set(bad as never), { code: "Invalid" }, JSON.stringify(bad));
  }
  await assert.rejects(db.session.get(null as never), { code: "Invalid" });
  await assert.rejects(db.session.expire("s1", 0), { code: "Invalid" });
  await assert.rejects(db.member.get({ teamId: 1 } as never), { code: "Invalid" });
  await assert.rejects(db.visit.findMany({ where: { nope: 1 } as never }), { code: "Invalid" });
  await assert.rejects(db.visit.findMany({ take: 0 }), { code: "Invalid" });
  assert.deepEqual(redis.log, []);
});

test("the library's refusal is an error with its code; a server never pushed to says so", async () => {
  const taken = new Error("UDB:Conflict Visit: token is taken script: udb_cache_create, on @user_function:25.");
  const db = await createClient(recorder({ udb_cache_create: taken, udb_cache_get: new Error("ERR Function not found") }));
  await assert.rejects(db.visit.create({ token: "t", customerId: 1 }), { code: "Conflict", message: "Conflict: Visit: token is taken" });
  await assert.rejects(db.counter.get(1), { code: "Configuration", message: /run `udb push`/ });
});

test("a schema of two datasources opens one client each", async () => {
  // The PostgreSQL adapter is only held until a statement runs, so a stand-in does here.
  const none = { query: async () => ({ columns: [], rows: [], affected: 0 }), close: async () => {} };
  const db = await createBoth({ main: none, cache: recorder({ udb_cache_get: ["id", '{"Int":1}', "hits", '{"Int":2}'] }) });
  assert.deepEqual(await db.cache.counter.get(1), { id: 1n, hits: 2n });
  assert.equal(typeof db.main.customer.findUnique, "function");
  db.close();
});

const url = process.env.UDB_REDIS_URL;
const udb = process.env.UDB_BIN ?? fileURLToPath(new URL("../../../target/debug/udb", import.meta.url));
const skip = !url ? "set UDB_REDIS_URL" : !existsSync(udb) ? "build udb: cargo build -p udb" : false;

test("over a Redis server: rows, unique values, indexes, defaults, relations and routines hold together", { skip }, async () => {
  const at = new URL(url!);
  at.pathname = "/10";
  const redis = await resp(at.href);
  assert.equal(await redis.command(["DBSIZE"]), 0, "database 10 of UDB_REDIS_URL must be empty: this test empties it");
  const env = { ...process.env, UDB_REDIS_URL: at.href };
  execFileSync(udb, ["push", fileURLToPath(new URL("./kv/cache.udb", import.meta.url)), "--datasource", "cache"], { env, stdio: "pipe" });
  const db = await createClient(redis);
  try {
    // Every type reads back as the SQL client returns it; an Int beyond 2^53 stays exact.
    const seenAt = new Date("2026-01-02T03:04:05.678Z");
    await db.session.set({ token: "s1", customerId: 9007199254740993n, tier: "gold", tags: ["a", "b"], seenAt });
    assert.deepEqual(await db.session.get("s1"), {
      token: "s1",
      customerId: 9007199254740993n,
      tier: "gold",
      tags: ["a", "b"],
      seenAt: BigInt(seenAt.getTime()) * 1000n,
    });
    // A write is the whole row: a nullable field left out is null, not the old value.
    await db.session.set({ token: "s1", customerId: 7, tier: "standard", tags: [] });
    assert.deepEqual(await db.session.get("s1"), { token: "s1", customerId: 7n, tier: "standard", tags: [], seenAt: null });
    assert.equal(await redis.command(["TTL", "session:s1"]), 60);
    assert.equal(await db.session.expire("s1", 600), true);
    assert.equal(await db.session.ttl("s1"), 600);
    assert.equal(await db.session.expire("s1", null), true);
    assert.equal(await db.session.ttl("s1"), null);
    assert.equal(await db.session.ttl("none"), undefined);
    assert.equal(await db.session.delete("s1"), true);
    assert.equal(await db.session.delete("s1"), false);
    // The library checks what the client did not: here a value that is not one of the enum's.
    await assert.rejects(redis.command(["FCALL", "udb_cache_set", "0", "Session", '{"f":["token","customerId","tier","tags"]}', '{"Text":"x"}', '{"Int":1}', '{"Text":"platinum"}', '{"Array":[]}']), /UDB:Invalid Session.tier: platinum is not one of its values/);

    // Defaults are filled in the server: a UUID, the enum's default, the server's clock.
    const first = await db.visit.create({ token: "t1", customerId: 7 });
    assert.match(first.id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    assert.equal(first.tier, "standard");
    assert.ok(first.at > 1_700_000_000_000_000n);
    // A unique value is one row's; the refused write leaves nothing behind.
    await assert.rejects(db.visit.create({ token: "t1", customerId: 8 }), { code: "Conflict" });
    assert.equal(await db.visit.count({ where: { customerId: 8 } }), 0);
    await db.visit.create({ token: "t2", customerId: 7, at: 20n, tier: "gold" });
    await db.visit.create({ token: "t3", customerId: 7, at: 10n });
    await db.visit.create({ token: "t4", customerId: 8, at: 15n });
    await db.visit.create({ token: "t5", customerId: -3, at: 1n });
    assert.deepEqual(await db.visit.findUnique({ token: "t1" }), first);
    assert.deepEqual(await db.visit.findUnique({ id: first.id }), first);
    assert.equal(await db.visit.findUnique({ token: "nope" }), null);
    // An index answers equality on its first field and a range on the next, in its order.
    const tokens = async (query: Parameters<typeof db.visit.findMany>[0]) => (await db.visit.findMany(query)).map((v) => v.token);
    assert.deepEqual(await tokens({ where: { customerId: 7 } }), ["t3", "t2", "t1"]);
    assert.deepEqual(await tokens({ where: { customerId: 7 }, desc: true, take: 2 }), ["t1", "t2"]);
    assert.deepEqual(await tokens({ where: { customerId: 7, at: { gt: 10n, lte: 20n } } }), ["t2"]);
    assert.deepEqual(await tokens({ where: { customerId: { lt: 8 } } }), ["t5", "t3", "t2", "t1"]);
    // A condition no index orders is checked on the rows the index gave.
    assert.deepEqual(await tokens({ where: { customerId: 7, tier: "gold" } }), ["t2"]);
    assert.equal(await db.visit.count({ where: { customerId: 7 } }), 3);
    assert.equal(await db.visit.count(), 5);
    // What no key or index answers is refused, not walked.
    await assert.rejects(db.visit.findMany({ where: { tier: "gold" } }), { code: "Invalid", message: /no key, unique value or index answers this query/ });

    // @@paging(cursor): a page, and the cursor of the one behind it. A row written between
    // two pages, before the cursor, neither repeats a row nor hides one.
    const first2 = await db.visit.findPage({ where: { customerId: 7 }, take: 2 });
    assert.deepEqual(first2.rows.map((v) => v.token), ["t3", "t2"]);
    await db.visit.create({ token: "t0", customerId: 7, at: 5n });
    const rest = await db.visit.findPage({ where: { customerId: 7 }, take: 2, after: first2.next });
    assert.deepEqual([rest.rows.map((v) => v.token), rest.next], [["t1"], null]);
    assert.equal(await db.visit.delete((await db.visit.findUnique({ token: "t0" }))!.id), true);
    const newest = await db.visit.findPage({ where: { customerId: 7 }, take: 1, desc: true });
    assert.deepEqual(newest.rows.map((v) => v.token), ["t1"]);
    const older = await db.visit.findPage({ where: { customerId: 7 }, take: 5, desc: true, after: newest.next });
    assert.deepEqual([older.rows.map((v) => v.token), older.next], [["t2", "t3"], null]);
    // A cursor belongs to its query.
    await assert.rejects(db.visit.findPage({ where: { customerId: 8 }, take: 1, after: first2.next }), { code: "Invalid", message: /the cursor is not one of this query/ });
    // More rows than one read of the index brings, with a condition no index orders: every
    // page is full until the last, and together they are the rows, once each, in order.
    for (let i = 0; i < 60; i++) await db.visit.create({ token: `p${i}`, customerId: 100, at: BigInt(i), tier: i % 2 ? "standard" : "gold" });
    const paged: string[] = [];
    let after: string | null = null;
    let pages = 0;
    do {
      const page: { rows: { token: string }[]; next: string | null } = await db.visit.findPage({ where: { customerId: 100, tier: "gold" }, take: 4, after });
      assert.ok(page.rows.length === 4 || page.next === null);
      paged.push(...page.rows.map((v) => v.token));
      after = page.next;
      pages++;
    } while (after !== null);
    assert.deepEqual(paged, Array.from({ length: 30 }, (_, i) => `p${i * 2}`));
    assert.ok(pages === 8 || pages === 9, `${pages} pages`);
    // @@paging(offset): skip passes over rows, and skip + take is capped by the model's max.
    assert.deepEqual(await tokens({ where: { customerId: 100 }, skip: 10, take: 3 }), ["p10", "p11", "p12"]);
    assert.deepEqual(await tokens({ where: { customerId: 100, tier: "gold" }, skip: 28, take: 5, desc: false }), ["p56", "p58"]);
    assert.deepEqual(await tokens({ where: { customerId: 7 }, skip: 1, take: 2 }), ["t2", "t1"]);
    await assert.rejects(db.visit.findMany({ where: { customerId: 7 }, skip: 49, take: 2 }), { code: "Invalid", message: /skip \+ take is at most 50/ });
    await assert.rejects(redis.command(["FCALL", "udb_cache_find", "0", "Visit", '{"w":[["customerId","=="]],"take":2,"skip":49}', '{"Int":7}']), /UDB:Invalid Visit: skip needs take, and skip \+ take is at most 50/);
    // A model whose schema picked neither takes neither, in the client and in the library.
    await assert.rejects(db.member.findMany({ where: { userId: "c" }, skip: 1, take: 1 }), { code: "Invalid", message: /Member has no @@paging\(offset\)/ });
    await assert.rejects(db.member.findPage({ where: { userId: "c" }, take: 1 }), { code: "Invalid", message: /Member has no @@paging\(cursor\)/ });
    await assert.rejects(redis.command(["FCALL", "udb_cache_find", "0", "Member", '{"w":[["userId","=="]],"take":1,"skip":1}', '{"Text":"c"}']), /UDB:Invalid Member has no @@paging\(offset\)/);
    await assert.rejects(redis.command(["FCALL", "udb_cache_find", "0", "Member", '{"w":[["userId","=="]],"take":1,"page":true}', '{"Text":"c"}', ""]), /UDB:Invalid Member has no @@paging\(cursor\)/);
    // A loop with `chunk 3`: the sixty rows are done three a call, twenty calls, each alone
    // on the server; a row written between two calls, behind where they have reached, is
    // done too. Nothing else is touched.
    const calls: string[][] = [];
    const counted = await createClient({
      ...redis,
      async command(args) {
        calls.push(args);
        if (calls.length === 2) await db.visit.create({ token: "late", customerId: 100, at: 1000n });
        return redis.command(args);
      },
    });
    await mark(counted, { customerId: 100, note: "seen" });
    assert.deepEqual([...new Set(calls.map((args) => args[1]))], ["udb_cache_fn_mark"]);
    assert.equal(calls.length, 21);
    assert.equal(calls[0].at(-1), "");
    assert.ok(calls.slice(1).every((args) => /^([0-9a-f]{2})+$/.test(args.at(-1)!)));
    const marked = await db.visit.findMany({ where: { customerId: 100 } });
    assert.deepEqual([marked.length, marked.every((v) => v.note === "seen")], [61, true]);
    assert.ok((await db.visit.findMany({ where: { customerId: 7 } })).every((v) => v.note === null));
    await forget(db, { customerId: 100 });

    // An update moves the row's index entries and unique value with it.
    const moved = await db.visit.update(first.id, { customerId: 8, token: "t9", note: "moved" });
    assert.deepEqual(moved, { ...first, customerId: 8n, token: "t9", note: "moved" });
    assert.deepEqual(await tokens({ where: { customerId: 8 } }), ["t4", "t9"]);
    assert.equal(await db.visit.findUnique({ token: "t1" }), null);
    await assert.rejects(db.visit.update(first.id, { token: "t2" }), { code: "Conflict" });
    assert.equal(await db.visit.update("00000000-0000-4000-8000-000000000000", { note: "x" }), null);

    // A row that expires leaves no ghost: its index entry gives nothing and its unique value is free.
    await db.visit.expire(first.id, 1);
    await new Promise((resolve) => setTimeout(resolve, 1100));
    assert.deepEqual(await tokens({ where: { customerId: 8 } }), ["t4"]);
    assert.equal(await db.visit.count({ where: { customerId: 8 } }), 1);
    await db.visit.create({ token: "t9", customerId: 9 });

    // Routines run in the server, one call each.
    assert.equal(await visits(db, { customerId: 7 }), 2n);
    await forget(db, { customerId: 7 });
    assert.equal(await visits(db, { customerId: 7 }), 0n);
    assert.equal(await db.visit.findUnique({ token: "t2" }), null);

    // A key of several fields; a relation needs its row, and takes its rows with it.
    await assert.rejects(db.member.set({ teamId: 1, userId: "a:b", role: "admin" }), { code: "Constraint" });
    await db.team.set({ id: 1, name: "one" });
    await db.team.set({ id: 2, name: "two" });
    await db.member.set({ teamId: 1, userId: "a:b", role: "admin" });
    await db.member.set({ teamId: 1, userId: "c", role: "dev" });
    await db.member.set({ teamId: 2, userId: "c", role: "dev" });
    assert.deepEqual(await db.member.get({ teamId: 1, userId: "a:b" }), { teamId: 1n, userId: "a:b", role: "admin" });
    assert.equal(await redis.command(["EXISTS", "Member:1:a%3Ab"]), 1);
    assert.equal(await db.member.count({ where: { userId: "c" } }), 2);
    assert.equal(await db.team.delete(1), true);
    assert.equal(await db.member.get({ teamId: 1, userId: "a:b" }), null);
    assert.deepEqual(await db.member.findMany({ where: { userId: "c" } }), [{ teamId: 2n, userId: "c", role: "dev" }]);
  } finally {
    await redis.command(["FLUSHDB"]);
    db.close();
  }
});
