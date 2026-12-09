// The key-value client of a redis datasource, generated from test/kv/cache.udb. It runs over
// a small in-memory stand-in for Redis, and over a real server too when UDB_REDIS_URL names
// one and the `redis` package is installed.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { RedisAdapter } from "../runtime/kv.ts";
import { nodeRedis } from "../adapters/node-redis.ts";
import { createClient } from "./kv/unified_db_cache.ts";
import { createClient as createBoth } from "./kv/unified_db.ts";

/** The commands the runtime sends, over a map of hashes with expiry times. */
function fake(now: () => number = Date.now): RedisAdapter & { keys(): string[]; log: string[][] } {
  const rows = new Map<string, { fields: Map<string, string>; until?: number }>();
  const live = (key: string) => {
    const row = rows.get(key);
    if (row?.until !== undefined && row.until <= now()) rows.delete(key);
    return rows.get(key);
  };
  const log: string[][] = [];
  const run = ([name, key, ...rest]: string[]): unknown => {
    const row = live(key);
    switch (name) {
      case "HGETALL":
        return [...(row?.fields ?? [])].flat();
      case "HSET": {
        const fields = row?.fields ?? new Map<string, string>();
        for (let i = 0; i < rest.length; i += 2) fields.set(rest[i], rest[i + 1]);
        rows.set(key, { ...row, fields });
        return rest.length / 2;
      }
      case "DEL":
        return rows.delete(key) && row ? 1 : 0;
      case "EXISTS":
        return row ? 1 : 0;
      case "EXPIRE":
        if (row) row.until = now() + Number(rest[0]) * 1000;
        return row ? 1 : 0;
      case "PERSIST":
        if (row) delete row.until;
        return row ? 1 : 0;
      case "TTL":
        return !row ? -2 : row.until === undefined ? -1 : Math.ceil((row.until - now()) / 1000);
      default:
        throw new Error(`the stand-in has no ${name}`);
    }
  };
  return {
    log,
    keys: () => [...rows.keys()].filter((key) => live(key)),
    async command(args) {
      log.push(args);
      return run(args);
    },
    async multi(commands) {
      log.push(["MULTI"], ...commands, ["EXEC"]);
      return commands.map(run);
    },
    close() {},
  };
}

async function exercise(adapter: RedisAdapter) {
  const db = await createClient(adapter);
  try {
    await db.session.delete("s1");
    assert.equal(await db.session.get("s1"), null);
    const seenAt = new Date("2026-01-02T03:04:05.678Z");
    await db.session.set({ token: "s1", customerId: 9007199254740993n, tier: "gold", tags: ["a", "b"], seenAt });
    // Every type reads back as the SQL client returns it; an Int beyond 2^53 stays exact.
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

    // `@@ttl(60)` starts with each write; `expire` changes it, and `null` keeps the row.
    const left = await db.session.ttl("s1");
    assert.ok(typeof left === "number" && left > 0 && left <= 60, String(left));
    assert.equal(await db.session.expire("s1", 600), true);
    assert.ok(((await db.session.ttl("s1")) as number) > 60);
    assert.equal(await db.session.expire("s1", null), true);
    assert.equal(await db.session.ttl("s1"), null);
    assert.equal(await db.session.ttl("nobody"), undefined);
    assert.equal(await db.session.expire("nobody", 5), false);
    assert.equal(await db.session.expire("nobody", null), false);

    // A model without @@ttl stays; an integer key is written as its digits.
    await db.counter.delete(42);
    await db.counter.set({ id: 42, hits: 1 });
    assert.equal(await db.counter.ttl(42n), null);
    assert.deepEqual(await db.counter.get(42), { id: 42n, hits: 1n });

    assert.equal(await db.session.delete("s1"), true);
    assert.equal(await db.session.delete("s1"), false);
    assert.equal(await db.counter.delete(42), true);
  } finally {
    db.close();
  }
}

test("a redis model is one hash per row, found by its key, with every type exact", async () => {
  const redis = fake();
  await exercise(redis);
  assert.deepEqual(redis.keys(), []);
});

test("a row is stored at table:key, written in one transaction, and expires", async () => {
  let clock = 1_000_000;
  const redis = fake(() => clock);
  const db = await createClient(redis);
  await db.session.set({ token: "s1", customerId: 1, tier: "gold", tags: [] });
  await db.counter.set({ id: 42n, hits: 3 });
  assert.deepEqual(redis.keys().sort(), ["Counter:42", "session:s1"]);
  // The old row goes, the new one and its expiry arrive, all or nothing.
  const names = redis.log.map((command) => command[0]);
  assert.deepEqual(names, ["MULTI", "DEL", "HSET", "EXPIRE", "EXEC", "MULTI", "DEL", "HSET", "EXEC"]);
  assert.deepEqual(redis.log[3], ["EXPIRE", "session:s1", "60"]);
  clock += 59_000;
  assert.notEqual(await db.session.get("s1"), null);
  clock += 1_000;
  assert.equal(await db.session.get("s1"), null);
  assert.notEqual(await db.counter.get(42), null);
});

test("what the database would refuse is refused before anything is sent", async () => {
  const redis = fake();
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
  assert.deepEqual(redis.log, []);
});

test("a schema of two datasources opens one client each", async () => {
  // The PostgreSQL adapter is only held until a statement runs, so a stand-in does here.
  const none = { query: async () => ({ columns: [], rows: [], affected: 0 }), close: async () => {} };
  const db = await createBoth({ main: none, cache: fake() });
  await db.cache.counter.set({ id: 1, hits: 2 });
  assert.deepEqual(await db.cache.counter.get(1), { id: 1n, hits: 2n });
  assert.equal(typeof db.main.customer.findUnique, "function");
  db.close();
});

const url = process.env.UDB_REDIS_URL;
test("the same over a Redis server", { skip: !url && "set UDB_REDIS_URL" }, async () => {
  // Not a dependency of this package: `npm install redis` to run this test.
  const name = "redis";
  const { createClient: connect } = await import(name);
  await exercise(nodeRedis(await connect({ url }).connect()));
});
