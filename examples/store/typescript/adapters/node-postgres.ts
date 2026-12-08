// udb:owned 9281b88e0e8e4f71 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// The node-postgres adapter: `npm install pg`. This file is yours; change it as you like.
// Usage: const db = await createClient(nodePostgres(process.env.DATABASE_URL!));
import pg from "pg";
import type { Adapter } from "../runtime/postgres.ts";

/** One connection from a PostgreSQL URL or a node-postgres client configuration. */
export async function nodePostgres(connection: string | pg.ClientConfig): Promise<Adapter> {
  // Every value arrives as text; the runtime reads it, so 64-bit integers stay exact.
  const types = { getTypeParser: () => (text: string) => text };
  const config = typeof connection === "string" ? { connectionString: connection } : connection;
  const client = new pg.Client({ ...config, types } as pg.ClientConfig);
  // A dropped connection fails the next query; it must not crash the process.
  client.on("error", () => {});
  await client.connect();
  return {
    async query(text, values) {
      const result = await client.query<(string | null)[]>({ text, values, rowMode: "array" });
      return {
        columns: result.fields.map((field) => ({ name: field.name, type: field.dataTypeID })),
        rows: result.rows,
        affected: result.rowCount ?? 0,
      };
    },
    close: () => client.end(),
  };
}
