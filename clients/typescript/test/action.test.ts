// The actions of test/action/shop.udb, end to end: each runs in PostgreSQL, and the redis
// writes it queued are made after that commits. Needs UDB_PG_URL to name a server where a
// database may be created, and the built `udb` (cargo build -p udb, or UDB_BIN) to push to it.
// Redis is a stand-in that records what it is sent, and a real server too when UDB_REDIS_URL
// names one and the `redis` package is installed.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import type { RedisAdapter } from "../runtime/kv.ts";
import { nodeRedis } from "../adapters/node-redis.ts";
import { adapter } from "./adapter.ts";
import { createClient } from "./action/unified_db.ts";
import { createClient as createMain, find, orders as ordersOf, place, signIn, signOut, spent, welcome } from "./action/unified_db_main.ts";

const url = process.env.UDB_PG_URL;
const udb = process.env.UDB_BIN ?? fileURLToPath(new URL("../../../target/debug/udb", import.meta.url));
const skip = !url ? "set UDB_PG_URL" : !existsSync(udb) ? "build udb: cargo build -p udb" : false;

/** Hashes in a map. `failAt` makes that MULTI, counted from 1, fail. */
function fake(failAt = 0): RedisAdapter & { rows: Map<string, Map<string, string>>; log: string[][] } {
  const rows = new Map<string, Map<string, string>>();
  const log: string[][] = [];
  let multis = 0;
  const run = ([name, key, ...rest]: string[]): unknown => {
    if (name === "HGETALL") return [...(rows.get(key) ?? [])].flat();
    if (name === "DEL") return rows.delete(key) ? 1 : 0;
    if (name === "EXPIRE") return rows.has(key) ? 1 : 0;
    if (name !== "HSET") throw new Error(`the stand-in has no ${name}`);
    const fields = rows.get(key) ?? new Map<string, string>();
    for (let i = 0; i < rest.length; i += 2) fields.set(rest[i], rest[i + 1]);
    rows.set(key, fields);
    return rest.length / 2;
  };
  return {
    rows,
    log,
    async command(args) {
      log.push(args);
      return run(args);
    },
    async multi(commands) {
      if (++multis === failAt) throw new Error("connection lost");
      log.push(...commands);
      return commands.map(run);
    },
    close() {},
  };
}

/** A database of its own with the schema pushed, opened with `redis`; `done` drops it. */
async function open(redis: RedisAdapter) {
  const name = `udb_action_${process.pid}_${Date.now() % 1_000_000}`;
  const admin = await adapter(url!);
  await admin.query(`CREATE DATABASE ${name}`, []);
  const at = new URL(url!);
  at.pathname = `/${name}`;
  const env = { ...process.env, UDB_PG_URL: at.href, UDB_REDIS_URL: "redis://127.0.0.1:1" };
  execFileSync(udb, ["push", fileURLToPath(new URL("./action/shop.udb", import.meta.url))], { env, stdio: "pipe" });
  const db = await createClient({ main: adapter(at.href), cache: redis });
  const done = async () => {
    db.close();
    await admin.query(`DROP DATABASE ${name} WITH (FORCE)`, []);
    await admin.close();
  };
  return { db, at: at.href, done };
}

const ref = "00010203-0405-0607-0809-0a0b0c0d0eff";
const joined = new Date("2026-01-02T03:04:05.678Z");
const big = 9007199254740993n;

async function seed(db: Awaited<ReturnType<typeof open>>["db"]) {
  await db.main.customer.create({ data: { id: 1, name: 'Ann "A" é', tier: "gold", joined } });
  await db.main.customer.create({ data: { id: 2, name: "Bo", tier: "standard" } });
  await db.main.customer.create({ data: { id: big, name: "Cy", tier: "gold" } });
  assert.equal(await place(db.main, { id: 7, customerId: 1, total: 2.5 }), 1n);
  assert.equal(await place(db.main, { id: 3, customerId: 1, total: 1e-7 }), 2n);
  assert.equal(await place(db.main, { id: 5, customerId: 2, total: 4 }), 1n);
}

test("an action returns what the model API reads and writes redis as the key-value client does", { skip }, async () => {
  const redis = fake();
  const { db, done } = await open(redis);
  try {
    await seed(db);
    // A row, rows and a value come back as the model API returns them, exact beyond 2^53.
    const ann = await db.main.customer.findUnique({ where: { id: 1 } });
    assert.deepEqual(await signIn(db.main, { customerId: 1, token: "s1", ref: ref }), ann);
    assert.deepEqual(await find(db.main, { customerId: big }), await db.main.customer.findUnique({ where: { id: big } }));
    assert.equal(await find(db.main, { customerId: 404 }), null);
    const orders = await db.main.order.findMany({ where: { customerId: 1 }, orderBy: { id: "asc" } });
    assert.equal(orders.length, 2);
    assert.deepEqual(await ordersOf(db.main, { customerId: 1 }), orders);
    assert.deepEqual(await ordersOf(db.main, { customerId: 404 }), []);
    assert.equal(await spent(db.main, { customerId: 1 }), 2.5000001);
    assert.equal(await spent(db.main, { customerId: 404 }), 0);

    // The row in redis is the one the key-value client reads, and byte for byte the one it writes.
    const session = {
      token: "s1",
      customerId: 1n,
      tier: "gold" as const,
      note: 'Ann "A" é',
      seenAt: BigInt(joined.getTime()) * 1000n,
      ref,
      ok: true,
      score: 1.5,
    };
    assert.deepEqual(await db.cache.session.get("s1"), session);
    const written = fake();
    const direct = await createClient({ main: { query: async () => ({ columns: [], rows: [], affected: 0 }), close: async () => {} }, cache: written });
    await direct.cache.session.set(session);
    assert.deepEqual(redis.rows.get("asession:s1"), written.rows.get("asession:s1"));
    assert.deepEqual(redis.log.slice(0, 3), written.log);
    assert.deepEqual(redis.log[2], ["EXPIRE", "asession:s1", "60"]);
    // The Go client is held to the same text (clients/go/action/action_test.go).
    assert.deepEqual(redis.log[1], [
      "HSET", "asession:s1", "token", `{"Text":"s1"}`, "customerId", `{"Int":1}`, "tier", `{"Text":"gold"}`,
      "note", `{"Text":"Ann \\"A\\" é"}`, "seenAt", `{"Timestamp":${BigInt(joined.getTime()) * 1000n}}`,
      "ref", `{"Uuid":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255]}`, "ok", `{"Bool":true}`, "score", `{"Float":1.5}`,
    ]);

    // A delete by key, and a row whose nullable columns are left out.
    await signOut(db.main, { token: "s1" });
    assert.equal(await db.cache.session.get("s1"), null);
    await welcome(db.main, { token: "w", customerId: 2 });
    assert.deepEqual(await db.cache.session.get("w-2"), {
      token: "w-2",
      customerId: 2n,
      tier: "standard",
      note: null,
      seenAt: null,
      ref: null,
      ok: false,
      score: 0,
    });
  } finally {
    await done();
  }
});

test("an action that fails writes nothing; a redis write that fails leaves postgres committed and is named", { skip }, async () => {
  const redis = fake(2);
  const { db, at, done } = await open(redis);
  try {
    await seed(db);
    // Raised in the database: nothing is committed and redis is not touched.
    await assert.rejects(signIn(db.main, { customerId: 404, token: "s", ref: ref }), /no such customer/);
    assert.deepEqual(redis.log, []);

    // The second of two writes fails: the order is committed, the first write stays, and the
    // error says which step it was.
    await assert.rejects(welcome(db.main, { token: "w", customerId: 2 }), {
      code: "Transport",
      message: /action `welcome`: redis step 2 of 2 \(set Session\) failed; postgres is committed: connection lost/,
    });
    assert.notEqual(await db.main.order.findUnique({ where: { id: -2 } }), null);
    assert.deepEqual([...redis.rows.keys()], ["asession:w"]);

    // Redis is written after the commit, so not from inside a transaction; an action that
    // only uses PostgreSQL is part of the transaction it is called in.
    await assert.rejects(
      db.main.transaction((tx) => tx.action.signOut("w")),
      { code: "Invalid", message: /writes redis after its transaction commits; call it outside a transaction/ },
    );
    await assert.rejects(
      db.main.transaction(async (tx) => {
        assert.equal(await tx.action.place(50, 2, 1), 3n);
        throw new Error("undo");
      }),
      /undo/,
    );
    assert.equal(await db.main.order.findUnique({ where: { id: 50 } }), null);

    // Without a redis connection such an action is refused before it runs.
    const alone = await createMain(adapter(at));
    try {
      await assert.rejects(welcome(alone, { token: "x", customerId: 1 }), { code: "Configuration" });
      assert.equal(await alone.order.findUnique({ where: { id: -1 } }), null);
      assert.equal((await ordersOf(alone, { customerId: 2 })).length, 2);
    } finally {
      alone.close();
    }
  } finally {
    await done();
  }
});

const redisUrl = process.env.UDB_REDIS_URL;
test("the same writes over a Redis server", { skip: skip || (!redisUrl && "set UDB_REDIS_URL") }, async () => {
  // Not a dependency of this package: `npm install redis` to run this test.
  const name = "redis";
  const { createClient: connect } = await import(name);
  const { db, done } = await open(nodeRedis(await connect({ url: redisUrl }).connect()));
  try {
    await seed(db);
    const token = `t${process.pid}`;
    await signIn(db.main, { customerId: 1, token: token, ref: ref });
    const found = await db.cache.session.get(token);
    assert.deepEqual(found && [found.customerId, found.note, found.seenAt, found.ref, found.score], [1n, 'Ann "A" é', BigInt(joined.getTime()) * 1000n, ref, 1.5]);
    const left = await db.cache.session.ttl(token);
    assert.ok(typeof left === "number" && left > 0 && left <= 60, String(left));
    await signOut(db.main, { token: token });
    assert.equal(await db.cache.session.get(token), null);
  } finally {
    await done();
  }
});
