// `db.cluster.status()`: a datasource that declares a `cluster` block gets the status call,
// which sends the statement `udb stats` and `udb cluster check` send. The client is
// generated here, from a schema written for the test, so the call is the generator's.
// Needs UDB_PG_URL and the built `udb` (cargo build -p udb, or UDB_BIN).
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import type { ClusterStatus } from "../runtime/orm.ts";
import { adapter } from "./adapter.ts";

const url = process.env.UDB_PG_URL;
const udb = process.env.UDB_BIN ?? fileURLToPath(new URL("../../../target/debug/udb", import.meta.url));
const skip = !url ? "set UDB_PG_URL" : !existsSync(udb) ? "build udb: cargo build -p udb" : false;

const schema = (cluster: string) => `datasource main {
  provider "postgresql"
  url      env("UDB_PG_URL")
${cluster}}

model Note {
  id   Int  @id
  body Text
}

generator typescript {
  output "client"
}
`;

test("a client of a datasource with a cluster block reads the cluster and its drift from the schema", { skip }, async () => {
  const dir = mkdtempSync(join(tmpdir(), "udb-cluster-"));
  try {
    const file = join(dir, "schema.udb");
    // A parameter this database does not have set, and a standby that does not exist.
    writeFileSync(file, schema('  cluster {\n    database {\n      work_mem "7MB"\n    }\n    standby nowhere {\n      lag "5s"\n    }\n  }\n'));
    execFileSync(udb, ["generate", file], { stdio: "pipe" });
    const generated = await import(pathToFileURL(join(dir, "client", "unified_db.ts")).href);
    const db = await generated.createClient(adapter(url!));
    try {
      const status: ClusterStatus = await db.cluster.status();
      assert.equal(status.role, "primary");
      assert.match(status.position ?? "", /^[0-9A-F]+\/[0-9A-F]+$/);
      assert.deepEqual(
        status.settings.map((s) => [s.scope, s.name, s.set, s.same]),
        [["database", "work_mem", "7MB", false]],
      );
      const nowhere = status.standbys.find((s) => s.name === "nowhere");
      assert.deepEqual(nowhere && [nowhere.declared, nowhere.connected], [true, false]);
      // Each difference from the schema is named; nothing in the reading says where a server is.
      const drift = status.drift.map((d) => d.what);
      assert.ok(drift.includes("setting work_mem") && drift.includes("standby nowhere"), JSON.stringify(status.drift));
      assert.ok(!JSON.stringify(status).includes("://"));
    } finally {
      db.close();
    }

    // Without the block the client has no such call.
    writeFileSync(file, schema(""));
    rmSync(join(dir, "client"), { recursive: true });
    execFileSync(udb, ["generate", file], { stdio: "pipe" });
    const plain = await import(pathToFileURL(join(dir, "client", "unified_db.ts")).href + "?plain");
    const none = await plain.createClient({ query: async () => ({ columns: [], rows: [], affected: 0 }), close: async () => {} });
    assert.equal(none.cluster, undefined);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
