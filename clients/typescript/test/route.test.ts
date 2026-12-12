// Read routing: with standbys, reads outside a transaction go to one of them and everything
// else stays on the primary; a client never reads from a standby anything older than its
// own last write. First over stand-in connections, which prove where each statement went;
// then over a real primary and its standby (UDB_PG_URL, UDB_PG_REPLICA_URL and the built
// `udb`), with replay paused so the standby is behind for certain.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { Orm, UnifiedDbError } from "../runtime/orm.ts";
import type { Executor } from "../runtime/orm.ts";
import { adapter } from "./adapter.ts";

const SCHEMA = JSON.stringify({
  version: 1,
  enums: [],
  models: [
    {
      name: "Note",
      table: "Note",
      namespace: "public",
      storage: "Durable",
      was: null,
      fields: [
        { name: "id", kind: { Scalar: { column: "id", ty: "Int", nullable: false, default: null, was: null } } },
        { name: "body", kind: { Scalar: { column: "body", ty: "Text", nullable: false, default: null, was: null } } },
      ],
      primary_key: ["id"],
      unique: [],
      indexes: [],
      json_indexes: [],
      search: [],
      edge: null,
    },
  ],
});

/** A connection that records what it is asked. `position` is its log position; `fail` makes its reads fail. */
class Server implements Executor {
  log: string[] = [];
  position = "0/10";
  fail = false;
  async execute(_transaction: unknown, operation: any): Promise<any> {
    const sql: string | undefined = operation?.Sql?.query;
    this.log.push(sql ?? operation);
    if (operation === "Begin") return { Transaction: 1 };
    if (operation === "Rollback") return "Ok";
    if (operation === "Commit") return { Receipt: {} };
    const one = (text: string) => ({ Rows: { columns: ["?"], rows: [[{ Text: text }]], affected: 0 } });
    if (sql === "SELECT pg_current_wal_lsn()::text") return one(this.position);
    if (sql?.startsWith("SELECT (pg_last_wal_replay_lsn() >=")) {
      // Positions here are `0/<hex>`: compared as numbers.
      const at = (lsn: string) => parseInt(lsn.split("/")[1], 16);
      return one(String(at(this.position) >= at(operation.Sql.params[0].Text)));
    }
    if (this.fail && sql?.startsWith("SELECT")) throw new UnifiedDbError("Conflict", "canceling statement due to conflict with recovery");
    return { Rows: { columns: [], rows: [], affected: 1 } };
  }
  /** The statements that were not about positions or transactions. */
  work(): string[] {
    return this.log.filter((entry) => !["Begin", "Commit", "Rollback"].includes(entry) && !entry.includes("wal_"));
  }
}

test("reads go to a standby and writes never do; after a write a standby is read only once it shows it", async () => {
  const [primary, eu] = [new Server(), new Server()];
  const orm = new Orm(primary, SCHEMA);
  orm.route([{ name: "eu", client: eu, lagMs: 5000 }]);
  const note = "Note";

  await orm.findMany(note, {});
  assert.deepEqual(orm.routed, { target: "standby", standby: "eu" });
  assert.equal(eu.work().length, 1);
  assert.match(eu.work()[0], /^SELECT /);
  assert.deepEqual(primary.work(), []);

  // A write runs on the primary and moves it on; the standby has not replayed it yet.
  primary.position = "0/20";
  await orm.executeRaw(`INSERT INTO "Note" VALUES (1, 'a')`);
  assert.equal(primary.work().length, 1);
  assert.match(primary.work()[0], /^INSERT /);
  await orm.findMany(note, {});
  assert.deepEqual(orm.routed, { target: "primary", pinned: "after-write" });
  assert.equal(eu.work().length, 1, "the standby was not read from while behind the write");
  // Still behind on the next read; once it has replayed the write it is read from again.
  await orm.count(note, {});
  assert.equal(orm.routed.target, "primary");
  eu.position = "0/20";
  await orm.findMany(note, {});
  assert.deepEqual(orm.routed, { target: "standby", standby: "eu" });

  // Inside a transaction every statement is the primary's, reads included.
  const before = eu.log.length;
  await orm.transaction(async (tx) => {
    await tx.findMany(note, {});
    await tx.executeRaw(`INSERT INTO "Note" VALUES (2, 'b')`);
  });
  assert.equal(eu.log.length, before);
  // Raw statements are the primary's too: the client cannot see into SQL text.
  await orm.queryRaw("SELECT 1");
  await orm.executeRaw("UPDATE x SET y = 1");
  assert.equal(eu.log.length, before);
  // A query known to only read may go to the standby, once it has caught up with the writes above.
  eu.position = primary.position;
  await orm.readRaw('SELECT "public"."total"()');
  assert.equal(orm.routed.target, "standby");

  // No statement that writes ever reached the standby.
  assert.ok(eu.work().every((sql) => /^SELECT /.test(sql)), JSON.stringify(eu.work()));
});

test("a transaction that only reads runs on a standby, under READ ONLY, and refuses a write before it is sent", async () => {
  const [primary, eu] = [new Server(), new Server()];
  const orm = new Orm(primary, SCHEMA);
  orm.route([{ name: "eu", client: eu, lagMs: 5000 }]);

  const rows = await orm.read(async (tx) => {
    await tx.findMany("Note", {});
    await tx.count("Note", {});
    // What would write is refused here, with nothing sent to either server.
    for (const write of [
      () => tx.create("Note", { data: { id: 1, body: "a" } }),
      () => tx.deleteMany("Note", {}),
      () => tx.executeRaw("CALL public.settle(1)"),
      () => tx.transaction((inner) => inner.updateMany("Note", { data: { body: "b" } })),
    ]) {
      await assert.rejects(write(), { code: "Invalid", message: /this transaction only reads/ });
    }
    return "done";
  });
  assert.equal(rows, "done");
  assert.deepEqual(orm.routed, { target: "standby", standby: "eu" });
  // One transaction on the standby: begun, made read-only first, its two reads, and discarded.
  const sent = eu.log.filter((entry) => !entry.includes("wal_"));
  assert.deepEqual([sent[0], sent[1], sent.at(-1), sent.length], ["Begin", "SET TRANSACTION READ ONLY", "Rollback", 5]);
  assert.ok(sent.slice(2, 4).every((sql) => /^SELECT /.test(sql)), JSON.stringify(sent));
  assert.deepEqual(primary.work(), []);

  // After a write of this client, the standby is used only once it shows that write.
  primary.position = "0/20";
  await orm.executeRaw(`INSERT INTO "Note" VALUES (1, 'a')`);
  const before = eu.log.length;
  await orm.read((tx) => tx.findMany("Note", {}));
  assert.deepEqual(orm.routed, { target: "primary", pinned: "after-write" });
  assert.equal(eu.log.filter((entry) => !entry.includes("wal_")).length, before - eu.log.slice(0, before).filter((entry) => entry.includes("wal_")).length);
  assert.deepEqual(primary.log.slice(-4, -2).concat(primary.log.at(-1)!), ["Begin", "SET TRANSACTION READ ONLY", "Rollback"]);
  eu.position = "0/20";
  await orm.read((tx) => tx.findMany("Note", {}));
  assert.deepEqual(orm.routed, { target: "standby", standby: "eu" });

  // A standby that fails part-way is not tried again on the primary: the work would run twice.
  eu.fail = true;
  let runs = 0;
  await assert.rejects(orm.read((tx) => (runs++, tx.findMany("Note", {}))), { code: "Conflict" });
  assert.equal(runs, 1);
  eu.fail = false;

  // Without a standby the transaction is the primary's, and still only reads.
  const alone = new Server();
  const plain = new Orm(alone, SCHEMA);
  await plain.read(async (tx) => {
    await tx.findMany("Note", {});
    await assert.rejects(tx.create("Note", { data: { id: 2, body: "b" } }), /this transaction only reads/);
  });
  assert.deepEqual([alone.log[0], alone.log[1], alone.log.at(-1), alone.log.length], ["Begin", "SET TRANSACTION READ ONLY", "Rollback", 4]);
});

test("as with read: true runs as the role on a standby; the row a request runs as is read on the primary", async () => {
  const withRoles = { ...JSON.parse(SCHEMA), roles: [{ name: "reader", inherits: [] }], auth: [{ name: "userId", ty: "Int", nullable: false }] };
  const [primary, eu] = [new Server(), new Server()];
  const orm = new Orm(primary, withRoles);
  orm.route([{ name: "eu", client: eu, lagMs: 5000 }]);
  await orm.as({ role: "reader", userId: 7 }, (tx) => tx.findMany("Note", {}), { read: true });
  assert.deepEqual(eu.work().slice(0, 3), ["SET TRANSACTION READ ONLY", 'SET LOCAL ROLE "reader"', "SELECT set_config($1, $2, true)"]);
  assert.match(eu.work()[3], /^SELECT /);
  assert.deepEqual(primary.work(), []);
  await assert.rejects(
    orm.as({ role: "reader", userId: 7 }, (tx) => tx.create("Note", { data: { id: 1, body: "a" } }), { read: true }),
    /this transaction only reads/,
  );
  // Without the option it is the primary's transaction, as before.
  await orm.as({ role: "reader", userId: 7 }, (tx) => tx.findMany("Note", {}));
  assert.equal(primary.work()[0], 'SET LOCAL ROLE "reader"');

  // `auth from Model`: the row is read on the primary, in a transaction of its own, before
  // the standby is used. With no such row nothing reaches the standby.
  const identity = { ...withRoles, auth: [], identity: { model: "Note", key: "userId", role: null, values: [["userId", "id"]] } };
  const [main, replica] = [new Server(), new Server()];
  const known = new Orm(main, identity);
  known.route([{ name: "eu", client: replica, lagMs: 5000 }]);
  await assert.rejects(known.as({ role: "reader", userId: 7 }, (tx) => tx.findMany("Note", {}), { read: true }), /no `Note` has id 7/);
  assert.match(main.work()[0], /^SELECT .* FROM "Note" AS t0 WHERE \(t0."id" = \$1\)/);
  assert.deepEqual([main.work().length, replica.log], [1, []]);
});

test("a standby that fails a read is retried once on the primary; one behind its bound is skipped", async () => {
  const [primary, eu, us] = [new Server(), new Server(), new Server()];
  const orm = new Orm(primary, SCHEMA);
  orm.route([
    { name: "eu", client: eu, lagMs: 5000 },
    { name: "us", client: us, lagMs: 5000 },
  ]);
  const note = "Note";
  // Standbys take turns.
  await orm.findMany(note, {});
  await orm.findMany(note, {});
  assert.deepEqual([eu.work().length, us.work().length], [1, 1]);

  eu.fail = true;
  await orm.findMany(note, {});
  assert.deepEqual(orm.routed, { target: "primary", pinned: "standby-error" });
  assert.equal(primary.work().length, 1);
  eu.fail = false;

  // After a write, `us` has replayed it and `eu` has not: reads go to `us` only.
  primary.position = "0/30";
  await orm.executeRaw(`INSERT INTO "Note" VALUES (3, 'c')`);
  us.position = "0/30";
  for (let i = 0; i < 3; i++) {
    await orm.findMany(note, {});
    assert.deepEqual(orm.routed, { target: "standby", standby: "us" });
  }
  // With no standby a client is what it was: every statement on its one connection.
  const alone = new Orm(new Server(), SCHEMA);
  await alone.findMany(note, {});
  assert.deepEqual(alone.routed, { target: "primary", pinned: "no-standbys" });
});

const [primaryUrl, replicaUrl] = [process.env.UDB_PG_URL, process.env.UDB_PG_REPLICA_URL];
const udb = process.env.UDB_BIN ?? fileURLToPath(new URL("../../../target/debug/udb", import.meta.url));
const skip = !primaryUrl || !replicaUrl ? "set UDB_PG_URL and UDB_PG_REPLICA_URL" : !existsSync(udb) ? "build udb: cargo build -p udb" : false;

test("over a primary and its standby: a read after a write returns the write while the standby is behind", { skip }, async () => {
  const name = `udb_route_${process.pid}`;
  const admin = await adapter(primaryUrl!);
  const standbyAdmin = await adapter(replicaUrl!);
  const at = (url: string) => {
    const out = new URL(url);
    out.pathname = `/${name}`;
    return out.href;
  };
  const dir = mkdtempSync(join(tmpdir(), "udb-route-"));
  try {
    await admin.query(`CREATE DATABASE ${name}`, []);
    const standby = String((await admin.query("SELECT application_name FROM pg_stat_replication WHERE state = 'streaming' LIMIT 1", [])).rows[0][0]);
    const file = join(dir, "schema.udb");
    writeFileSync(
      file,
      `datasource main {\n  provider "postgresql"\n  url      env("T_PRIMARY")\n\n  cluster {\n    standby ${standby} {\n      lag "5s"\n      url env("T_STANDBY")\n    }\n  }\n}\n\nmodel Note {\n  id   Int  @id\n  body Text\n}\n\nfunction notes(): Int {\n  return count(Note)\n}\n\ngenerator typescript {\n  output "client"\n}\n`,
    );
    const env = { ...process.env, T_PRIMARY: at(primaryUrl!), T_STANDBY: at(replicaUrl!) };
    execFileSync(udb, ["push", file], { env, stdio: "pipe" });
    execFileSync(udb, ["generate", file], { env, stdio: "pipe" });
    const generated = await import(pathToFileURL(join(dir, "client", "unified_db.ts")).href);
    // The standby must have the database before a client connects to it there.
    const caughtUp = async () => {
      const lsn = (await admin.query("SELECT pg_current_wal_lsn()::text", [])).rows[0][0];
      for (let i = 0; i < 100; i++) {
        if ((await standbyAdmin.query("SELECT (pg_last_wal_replay_lsn() >= $1::pg_lsn)::text", [lsn])).rows[0][0] === "true") return;
        await new Promise((resolve) => setTimeout(resolve, 50));
      }
      throw new Error("the standby did not catch up");
    };
    await caughtUp();

    // An address that is not a standby is refused before any call.
    await assert.rejects(generated.createClient(adapter(at(primaryUrl!)), { standbys: { [standby]: adapter(at(primaryUrl!)) } }), /is not a standby/);

    const db = await generated.createClient(adapter(at(primaryUrl!)), { standbys: { [standby]: adapter(at(replicaUrl!)) } });
    try {
      assert.deepEqual(await db.note.findMany(), []);
      assert.deepEqual(db.orm.routed, { target: "standby", standby });

      // Replay stops on the standby: whatever is written now, it cannot show.
      await standbyAdmin.query("SELECT pg_wal_replay_pause()", []);
      await db.note.create({ data: { id: 1, body: "written" } });
      assert.deepEqual(await db.note.findMany(), [{ id: 1n, body: "written" }]);
      assert.deepEqual(db.orm.routed, { target: "primary", pinned: "after-write" });
      assert.equal(await generated.notes(db), 1n);
      assert.equal(db.orm.routed.target, "primary");

      // Once it has replayed the write, reads return to it, and a function that only reads with them.
      await standbyAdmin.query("SELECT pg_wal_replay_resume()", []);
      await caughtUp();
      assert.deepEqual(await db.note.findMany(), [{ id: 1n, body: "written" }]);
      assert.deepEqual(db.orm.routed, { target: "standby", standby });
      assert.equal(await generated.notes(db), 1n);
      assert.deepEqual(db.orm.routed, { target: "standby", standby });

      // A transaction that only reads: its statements see one snapshot, on the standby.
      const inRecovery = async (tx: typeof db) => (await tx.orm.queryRaw("SELECT pg_is_in_recovery()::text, current_setting('transaction_read_only')")).rows[0];
      const read = await db.read(async (tx: typeof db) => {
        await assert.rejects(tx.note.create({ data: { id: 2, body: "refused" } }), /this transaction only reads/);
        return [await tx.note.findMany(), await tx.note.count(), await inRecovery(tx)];
      });
      assert.deepEqual(read, [[{ id: 1n, body: "written" }], 1, ["true", "on"]]);
      assert.deepEqual(db.orm.routed, { target: "standby", standby });
      // While the standby is behind this client's write, the transaction is the primary's,
      // and the server refuses a write the client cannot see: nothing is written anywhere.
      await standbyAdmin.query("SELECT pg_wal_replay_pause()", []);
      await db.note.create({ data: { id: 3, body: "second" } });
      assert.deepEqual(await db.read(async (tx: typeof db) => [await tx.note.count(), await inRecovery(tx)]), [2, ["false", "on"]]);
      assert.deepEqual(db.orm.routed, { target: "primary", pinned: "after-write" });
      await assert.rejects(
        db.read((tx: typeof db) => tx.orm.queryRaw(`INSERT INTO "Note" VALUES (4, 'raw')`)),
        /read-only transaction/,
      );
      assert.equal(await db.transaction((tx: typeof db) => tx.note.count()), 2);
    } finally {
      await standbyAdmin.query("SELECT pg_wal_replay_resume()", []).catch(() => {});
      db.close();
    }
  } finally {
    await admin.query(`DROP DATABASE IF EXISTS ${name} WITH (FORCE)`, []).catch(() => {});
    await admin.close();
    await standbyAdmin.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a mirror is read and never written: a write is refused before anything is sent", async () => {
  const server = new Server();
  const orm = new Orm(server, JSON.stringify({ ...JSON.parse(SCHEMA), mirrors: ["Note"] }));
  await orm.findMany("Note", {});
  assert.equal(await orm.count("Note", {}), 0);
  const sent = server.log.length;
  const writes: (() => unknown)[] = [
    () => orm.create("Note", { data: { id: 1, body: "a" } }),
    () => orm.createMany("Note", { data: [{ id: 1, body: "a" }] }),
    () => orm.update("Note", { where: { id: 1 }, data: { body: "b" } }),
    () => orm.upsert("Note", { where: { id: 1 }, create: { id: 1, body: "a" }, update: { body: "b" } }),
    () => orm.delete("Note", { where: { id: 1 } }),
    () => orm.updateMany("Note", { data: { body: "b" } }),
    () => orm.deleteMany("Note", {}),
  ];
  for (const write of writes) {
    assert.throws(write, { code: "Invalid", message: /`Note` is a mirror of another datasource: it is read here and written where it is published/ });
  }
  assert.equal(server.log.length, sent);
});
