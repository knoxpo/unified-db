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
