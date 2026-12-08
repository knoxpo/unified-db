// A tenant must have its schema: PostgreSQL would otherwise skip the missing schema in the
// search path and resolve tenant tables in public. Needs UDB_PG_URL (any database).
import assert from "node:assert/strict";
import { test } from "node:test";
import { createClient } from "./unified_db.ts";
import { adapter } from "./adapter.ts";

const url = process.env.UDB_PG_URL;
test("a tenant without a schema is refused before any table is read", { skip: !url && "set UDB_PG_URL" }, async () => {
  await assert.rejects(createClient(adapter(url!), { tenant: "no_such_tenant_udb" }), /tenant no_such_tenant_udb has no schema/);
  await assert.rejects(createClient(adapter(url!), { tenant: "Bad-Name" }), { code: "Invalid" });
});

test("a dropped connection is never quietly replaced by one without the session's setup", { skip: !url && "set UDB_PG_URL" }, async () => {
  const victim = await adapter(url!);
  const other = await adapter(url!);
  try {
    const { rows } = await victim.query("SELECT pg_backend_pid()::text", []);
    await other.query("SELECT pg_terminate_backend($1::int)::text", [rows[0][0]]);
    await new Promise((resolve) => setTimeout(resolve, 200));
    // A new connection would have lost the tenant's search path: every later query fails.
    for (let i = 0; i < 2; i++) {
      await assert.rejects(victim.query("SELECT 1", []));
    }
  } finally {
    await other.close();
    await victim.close().catch(() => {});
  }
});
