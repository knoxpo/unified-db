// `as` runs a transaction as one of the schema's roles with its `auth` values set for that
// transaction only. The policy here is written by hand as `udb push` writes it, so this
// tests the client's half. Needs UDB_PG_URL with a user that may create roles.
import assert from "node:assert/strict";
import { test } from "node:test";
import { connect } from "../runtime/postgres.ts";
import { adapter } from "./adapter.ts";

const url = process.env.UDB_PG_URL;
test("as switches role and sets auth values for one transaction only", { skip: !url && "set UDB_PG_URL" }, async () => {
  const id = `${process.pid}_${Date.now() % 100000}`;
  const [role, table] = [`reader_${id}`, `notes_${id}`];
  const setup = await adapter(url!);
  const sql = (text: string) => setup.query(text, []);
  await sql(`CREATE TABLE "${table}" (id bigint PRIMARY KEY, owner bigint NOT NULL)`);
  try {
    await sql(`INSERT INTO "${table}" VALUES (1, 1), (2, 2), (3, 1)`);
    await sql(`CREATE ROLE "${role}" NOLOGIN`);
    await sql(`GRANT "${role}" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE`);
    await sql(`GRANT SELECT ON "${table}" TO "${role}"`);
    await sql(`ALTER TABLE "${table}" ENABLE ROW LEVEL SECURITY`);
    await sql(
      `CREATE POLICY own ON "${table}" FOR SELECT TO "${role}" ` +
        `USING (owner = NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)`,
    );
    const schema = {
      enums: [],
      models: [],
      roles: [{ name: role }],
      auth: [{ name: "userId", ty: "Int", nullable: false }],
    };
    const db = await connect(await adapter(url!), schema as any);
    try {
      const ids = async (tx: typeof db) =>
        (await tx.queryRaw(`SELECT id FROM "${table}" ORDER BY id`)).rows.map((r) => Number(r[0]));
      assert.deepEqual(await db.as({ role, userId: 1 }, ids), [1, 3]);
      assert.deepEqual(await db.as({ role, userId: 2n }, ids), [2]);
      // Unset, the value is null and the policy matches nothing.
      assert.deepEqual(await db.as({ role }, ids), []);
      // Nothing outlives the transaction: the login is itself again, the value unset.
      const after = await db.queryRaw("SELECT current_user::text = $1, current_setting('udb.userid', true)", [
        { Text: role },
      ]);
      assert.equal(after.rows[0][0], false);
      assert.ok(after.rows[0][1] === null || after.rows[0][1] === "");
      // The owner, outside `as`, is not restricted.
      assert.deepEqual(await ids(db), [1, 2, 3]);
      // A failure inside rolls the transaction, role and values back.
      await assert.rejects(db.as({ role, userId: 1 }, async (tx) => {
        await tx.queryRaw(`UPDATE "${table}" SET owner = 9`);
      }), /permission denied/);
      assert.deepEqual(await ids(db), [1, 2, 3]);
      // Refused before any statement: an undeclared role or value, or `as` inside a transaction.
      assert.throws(() => db.as({ role: "postgres" }, ids), /not a role of the schema/);
      assert.throws(() => db.as({ role, tenantId: 1 }, ids), /not a value of the schema's auth block/);
      await db.transaction(async (tx) => {
        assert.throws(() => tx.as({ role, userId: 1 }, ids), /not inside a transaction/);
      });
    } finally {
      (db.client as { close?(): void }).close?.();
    }
  } finally {
    await sql(`DROP TABLE IF EXISTS "${table}"`);
    await sql(`DROP ROLE IF EXISTS "${role}"`);
    await setup.close();
  }
});

// `auth from Model`: the caller passes only the key; the role and values come from that row,
// read before the role takes effect. No row, or a role the schema does not declare, is refused.
test("as reads the role and values from the identity row", { skip: !url && "set UDB_PG_URL" }, async () => {
  const id = `${process.pid}_${Date.now() % 100000}`;
  const [role, notes, members] = [`member_${id}`, `notes_${id}`, `members_${id}`];
  const setup = await adapter(url!);
  const sql = (text: string) => setup.query(text, []);
  await sql(`CREATE TABLE "${notes}" (id bigint PRIMARY KEY, owner bigint NOT NULL)`);
  await sql(`CREATE TABLE "${members}" (id bigint PRIMARY KEY, kind text)`);
  try {
    await sql(`INSERT INTO "${notes}" VALUES (1, 1), (2, 2), (3, 1)`);
    await sql(`INSERT INTO "${members}" VALUES (1, '${role}'), (2, 'postgres'), (3, NULL)`);
    await sql(`CREATE ROLE "${role}" NOLOGIN`);
    await sql(`GRANT "${role}" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE`);
    await sql(`GRANT SELECT ON "${notes}" TO "${role}"`);
    await sql(`ALTER TABLE "${notes}" ENABLE ROW LEVEL SECURITY`);
    await sql(
      `CREATE POLICY own ON "${notes}" FOR SELECT TO "${role}" ` +
        `USING (owner = (SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint))`,
    );
    const scalar = (name: string, ty: string, nullable: boolean) => ({
      name,
      kind: { Scalar: { column: name, ty, nullable, default: null, was: null } },
    });
    const member = {
      name: "Member",
      table: members,
      namespace: "public",
      storage: "Durable",
      was: null,
      fields: [scalar("id", "Int", false), scalar("kind", "Text", true)],
      primary_key: ["id"],
      unique: [],
      indexes: [],
      json_indexes: [],
      search: [],
      edge: null,
    };
    const schema = {
      enums: [],
      models: [member],
      roles: [{ name: role }],
      auth: [{ name: "userId", ty: "Int", nullable: false }],
      identity: { model: "Member", key: "userId", role: "kind", values: [["userId", "id"]] },
    };
    const db = await connect(await adapter(url!), schema as any);
    try {
      const ids = async (tx: typeof db) =>
        (await tx.queryRaw(`SELECT id FROM "${notes}" ORDER BY id`)).rows.map((r) => Number(r[0]));
      assert.deepEqual(await db.as({ userId: 1 }, ids), [1, 3]);
      const who = await db.as({ userId: 1 }, (tx) => tx.queryRaw("SELECT current_user::text"));
      assert.equal(who.rows[0][0], role);
      // The row's role must be one of the schema's, and the row must exist.
      await assert.rejects(db.as({ userId: 2 }, ids), /`postgres` is not a role of the schema/);
      await assert.rejects(db.as({ userId: 3 }, ids), /is not a role of the schema/);
      await assert.rejects(db.as({ userId: 99 }, ids), /no `Member` has id 99/);
      // Only the key is passed: the role and the other values are the row's.
      assert.throws(() => db.as({ role, userId: 1 }, ids), /`role` is read from `Member`: pass `userId`/);
      assert.throws(() => db.as({}, ids), /pass `userId`/);
    } finally {
      (db.client as { close?(): void }).close?.();
    }
  } finally {
    await sql(`DROP TABLE IF EXISTS "${notes}"`);
    await sql(`DROP TABLE IF EXISTS "${members}"`);
    await sql(`DROP ROLE IF EXISTS "${role}"`);
    await setup.close();
  }
});
