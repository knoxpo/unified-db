// The postgres.js adapter: `npm install postgres` (runs on Node, Bun and Deno). This file is
// yours; change it as you like.
// Usage: const db = await createClient(postgresJs(process.env.DATABASE_URL!));
import postgres from "postgres";
import type { Adapter } from "../runtime/postgres.ts";

/** One connection from a PostgreSQL URL. `options` go to postgres.js, except `max`. */
export async function postgresJs(url: string, options: postgres.Options<{}> = {}): Promise<Adapter> {
  // Values arrive as PostgreSQL text already: JSON must not be stringified a second time.
  const asText = (x: unknown) => x as string;
  const json = { to: 114, from: [114], serialize: asText, parse: asText };
  const jsonb = { to: 3802, from: [3802], serialize: asText, parse: asText };
  // One connection, so BEGIN and COMMIT reach the same session.
  const sql = postgres(url, { onnotice: () => {}, ...options, types: { ...options.types, json, jsonb }, max: 1 });
  const text = new TextDecoder();
  return {
    async query(statement, values) {
      // `raw()` keeps each value as the bytes PostgreSQL sent, which are its text form.
      const result = await sql.unsafe(statement, values as postgres.ParameterOrJSON<never>[]).raw();
      return {
        columns: (result.columns ?? []).map((column) => ({ name: column.name, type: column.type })),
        rows: result.map((row) => row.map((value) => (value === null ? null : text.decode(value)))),
        affected: result.count ?? result.length,
      };
    },
    close: () => sql.end(),
  };
}
