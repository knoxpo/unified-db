// The adapter a PostgreSQL test runs on: UDB_TS_ADAPTER names one (node-postgres, the
// default; postgres-js; bun, which needs the Bun runtime). Loaded only when a test needs it.
import type { Adapter } from "../runtime/postgres.ts";

export const adapterName = process.env.UDB_TS_ADAPTER ?? "node-postgres";

export async function adapter(url: string): Promise<Adapter> {
  switch (adapterName) {
    case "node-postgres":
      return (await import("../adapters/node-postgres.ts")).nodePostgres(url);
    case "postgres-js":
      return (await import("../adapters/postgres-js.ts")).postgresJs(url);
    case "bun":
      return (await import("../adapters/bun.ts")).bunSql(url);
    default:
      throw new Error(`UDB_TS_ADAPTER=${adapterName}: use node-postgres, postgres-js or bun`);
  }
}
