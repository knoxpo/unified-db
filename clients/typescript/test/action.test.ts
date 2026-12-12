// The actions of test/action/shop.udb, end to end: each runs in PostgreSQL and queues its
// redis writes in the outbox table in the same transaction; after the commit they are made
// by one FCALL each. Needs UDB_PG_URL to name a server where a database may be created, and
// the built `udb` (cargo build -p udb, or UDB_BIN) to push to it. Redis is a stand-in that
// records what it is sent, and a real server too when UDB_REDIS_URL names one (its database
// 9, which must be empty). With UDB_OUTBOX=counter the schema is pushed with
// `outbox "counter"` on the redis datasource: the client is the same, and so is every result.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import type { RedisAdapter } from "../runtime/kv.ts";
import { resp } from "./resp.ts";
import { adapter } from "./adapter.ts";
import { createClient } from "./action/unified_db.ts";
import { createClient as createMain, find, orders as ordersOf, place, signIn, signOut, spent, welcome } from "./action/unified_db_main.ts";

const url = process.env.UDB_PG_URL;
const udb = process.env.UDB_BIN ?? fileURLToPath(new URL("../../../target/debug/udb", import.meta.url));
const skip = !url ? "set UDB_PG_URL" : !existsSync(udb) ? "build udb: cargo build -p udb" : false;

/** Records every FCALL and answers 1. `failAt` makes that call, counted from 1, fail. */
function fake(failAt = 0): RedisAdapter & { log: string[][] } {
  const log: string[][] = [];
  let calls = 0;
  return {
    log,
    async command(args) {
      if (args[0] !== "FCALL") throw new Error(`the stand-in has no ${args[0]}`);
      if (++calls === failAt) throw new Error("connection lost");
      log.push(args);
      return 1;
    },
    async multi() {
      throw new Error("the client sends no MULTI");
    },
    close() {},
  };
}

/** The schema as it is pushed: with UDB_OUTBOX=counter, the versions of queued writes are a counter. */
function schemaFile(): string {
  const file = fileURLToPath(new URL("./action/shop.udb", import.meta.url));
  if (process.env.UDB_OUTBOX !== "counter") return file;
  const copy = join(mkdtempSync(join(tmpdir(), "udb-action-")), "shop.udb");
  const text = readFileSync(file, "utf8").replace('provider "redis"', 'provider "redis"\n  outbox   "counter"');
  // The copy is pushed, not generated from: its generator's output path is not its own.
  writeFileSync(copy, text.slice(0, text.indexOf("generator go")));
  return copy;
}

/**
 * A database of its own with the schema pushed, opened with `redis`; `done` drops it. With
 * `redisUrl` the redis datasource is pushed there too.
 */
async function open(redis: RedisAdapter, redisUrl?: string) {
  const name = `udb_action_${process.pid}_${Date.now() % 1_000_000}`;
  const admin = await adapter(url!);
  await admin.query(`CREATE DATABASE ${name}`, []);
  const at = new URL(url!);
  at.pathname = `/${name}`;
  const env = { ...process.env, UDB_PG_URL: at.href, UDB_REDIS_URL: redisUrl ?? "redis://127.0.0.1:1" };
  const only = redisUrl ? [] : ["--datasource", "main"];
  execFileSync(udb, ["push", schemaFile(), ...only], { env, stdio: "pipe" });
  const db = await createClient({ main: adapter(at.href), cache: redis });
  const done = async () => {
    db.close();
    await admin.query(`DROP DATABASE ${name} WITH (FORCE)`, []);
    await admin.close();
  };
  /** The writes still waiting in the outbox: how often each was tried, and its last error. */
  const queued = async () =>
    (await db.main.orm.queryRaw('SELECT "attempts", "error" FROM "public"."_udb_outbox" ORDER BY "v", "id"')).rows;
  return { db, at: at.href, done, queued };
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

test("an action returns what the model API reads and queues its redis writes, made after the commit", { skip }, async () => {
  const redis = fake();
  const { db, done, queued } = await open(redis);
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

    // The write is one call of the redis datasource's library: the model, the fields, a
    // version, and each value as the text the key-value client stores. The Go client is
    // held to the same text (clients/go/action/action_test.go).
    assert.equal(redis.log.length, 1);
    const [, name, keys, model, shape, ...values] = redis.log[0];
    assert.deepEqual([name, keys, model], ["udb_cache_apply", "0", "Session"]);
    const sent = JSON.parse(shape) as { op: string; v: string; f: string[] };
    assert.deepEqual([sent.op, sent.f], ["set", ["token", "customerId", "tier", "note", "seenAt", "ref", "ok", "score"]]);
    assert.match(sent.v, /^[1-9][0-9]{15,}$/);
    assert.deepEqual(values, [
      `{"Text":"s1"}`, `{"Int":1}`, `{"Text":"gold"}`, `{"Text":"Ann \\"A\\" é"}`, `{"Timestamp":${BigInt(joined.getTime()) * 1000n}}`,
      `{"Uuid":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255]}`, `{"Bool":true}`, `{"Float":1.5}`,
    ]);
    // Made, so no longer queued.
    assert.deepEqual(await queued(), []);

    // A delete by key, with a later version; then two writes of one action, in order.
    await signOut(db.main, { token: "s1" });
    const gone = JSON.parse(redis.log[1][4]) as { op: string; v: string };
    assert.deepEqual([redis.log[1][3], gone.op, redis.log[1].slice(5)], ["Session", "delete", [`{"Text":"s1"}`]]);
    assert.ok(BigInt(gone.v) > BigInt(sent.v));
    await welcome(db.main, { token: "w", customerId: 2 });
    const two = redis.log.slice(2).map((call) => [call[5], BigInt((JSON.parse(call[4]) as { v: string }).v)] as const);
    assert.deepEqual(two.map(([token]) => token), [`{"Text":"w"}`, `{"Text":"w-2"}`]);
    assert.ok(two[1][1] > two[0][1] && two[0][1] > BigInt(gone.v));
    // A column `set` leaves out is null.
    assert.deepEqual(redis.log[3].slice(5), [`{"Text":"w-2"}`, `{"Int":2}`, `{"Text":"standard"}`, `"Null"`, `"Null"`, `"Null"`, `{"Bool":false}`, `{"Float":0}`]);
  } finally {
    await done();
  }
});

test("an action that fails queues nothing; a redis write that fails stays queued, with postgres committed, and the next drain makes it", { skip }, async () => {
  const redis = fake(2);
  const { db, at, done, queued } = await open(redis);
  try {
    await seed(db);
    // Raised in the database: nothing is committed, nothing is queued and redis is not touched.
    await assert.rejects(signIn(db.main, { customerId: 404, token: "s", ref: ref }), /no such customer/);
    assert.deepEqual(redis.log, []);
    assert.deepEqual(await queued(), []);

    // The second of two writes fails: the order is committed, the first write is made, and
    // the second waits in the outbox with what went wrong. Nothing is lost.
    await assert.rejects(welcome(db.main, { token: "w", customerId: 2 }), {
      code: "Transport",
      message: /action `welcome`: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: connection lost/,
    });
    assert.notEqual(await db.main.order.findUnique({ where: { id: -2 } }), null);
    assert.deepEqual(redis.log.map((call) => call[5]), [`{"Text":"w"}`]);
    assert.deepEqual(await queued(), [[1n, "connection lost"]]);
    assert.deepEqual(await db.main.orm.drain(), { made: 1, failed: 0 });
    assert.deepEqual(redis.log.map((call) => call[5]), [`{"Text":"w"}`, `{"Text":"w-2"}`]);
    assert.deepEqual(await queued(), []);
    assert.deepEqual(await db.main.orm.drain(), { made: 0, failed: 0 });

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
test("over a Redis server: the queued writes become the rows the key-value client reads, and an older write never undoes a newer one", { skip: skip || (!redisUrl && "set UDB_REDIS_URL") }, async () => {
  const cache = new URL(redisUrl!);
  cache.pathname = "/9";
  const redis = await resp(cache.href);
  assert.equal(await redis.command(["DBSIZE"]), 0, "database 9 of UDB_REDIS_URL must be empty: this test empties it");
  const { db, done } = await open(redis, cache.href);
  try {
    await seed(db);
    await signIn(db.main, { customerId: 1, token: "s1", ref: ref });
    assert.deepEqual(await db.cache.session.get("s1"), {
      token: "s1",
      customerId: 1n,
      tier: "gold",
      note: 'Ann "A" é',
      seenAt: BigInt(joined.getTime()) * 1000n,
      ref,
      ok: true,
      score: 1.5,
    });
    const left = await db.cache.session.ttl("s1");
    assert.ok(typeof left === "number" && left > 0 && left <= 60, String(left));
    await signOut(db.main, { token: "s1" });
    assert.equal(await db.cache.session.get("s1"), null);

    // Writes of one row may reach redis in any order, and more than once. The row's version
    // decides: a write is made only when it is newer than what the row holds, or held.
    const apply = (op: string, v: number, token: string, customerId?: number) =>
      redis.command([
        "FCALL", "udb_cache_apply", "0", "Session",
        JSON.stringify(op === "set" ? { op, v: String(v), f: ["token", "customerId", "tier", "ok", "score"] } : { op, v: String(v) }),
        `{"Text":"${token}"}`,
        ...(op === "set" ? [`{"Int":${customerId}}`, `{"Text":"gold"}`, `{"Bool":true}`, `{"Float":1}`] : []),
      ]);
    const holder = async (token: string) => (await db.cache.session.get(token))?.customerId ?? null;
    assert.equal(await apply("set", 50, "v", 5), 1);
    assert.equal(await apply("set", 30, "v", 3), 0); // older: not made
    assert.equal(await apply("set", 50, "v", 9), 0); // the same write again: not made twice
    assert.equal(await holder("v"), 5n);
    assert.equal(await apply("set", 70, "v", 7), 1);
    assert.equal(await holder("v"), 7n);
    // A delete leaves its version behind, so an older set that arrives late brings nothing back.
    assert.equal(await apply("delete", 90, "v"), 1);
    assert.equal(await apply("set", 80, "v", 8), 0);
    assert.equal(await holder("v"), null);
    assert.equal(await apply("delete", 60, "v"), 0);
    assert.equal(await apply("set", 100, "v", 10), 1);
    assert.equal(await holder("v"), 10n);
    // A write made directly keeps the row's version: a queued write older than it is still refused.
    await db.cache.session.set({ token: "v", customerId: 11, tier: "gold", ok: true, score: 1 });
    assert.equal(await apply("set", 95, "v", 9), 0);
    assert.equal(await holder("v"), 11n);
  } finally {
    await redis.command(["FLUSHDB"]);
    await done();
  }
});
