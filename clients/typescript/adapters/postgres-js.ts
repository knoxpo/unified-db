// The postgres.js adapter: `npm install postgres` (runs on Node, Bun and Deno). This file is
// yours; change it as you like.
// Usage: const db = await createClient(postgresJs(process.env.DATABASE_URL!));
import postgres from "postgres";
import type { Adapter } from "../runtime/postgres.ts";

/**
 * One connection from a PostgreSQL URL. `options` go to postgres.js, except those that would
 * let it open a second connection: `max`, `max_lifetime`, `idle_timeout` and `onclose`.
 */
export async function postgresJs(url: string, options: postgres.Options<{}> = {}): Promise<Adapter> {
  // Values arrive as PostgreSQL text already: JSON must not be stringified a second time.
  const asText = (x: unknown) => x as string;
  const json = { to: 114, from: [114], serialize: asText, parse: asText };
  const jsonb = { to: 3802, from: [3802], serialize: asText, parse: asText };
  // The runtime sets the session up once (time zone, text styles, a tenant's search path).
  // postgres.js would quietly open a new connection without that setup when the first one is
  // recycled or dropped, so there is one connection, never recycled, and once it closes every
  // later query fails instead.
  let lost = false;
  const sql = postgres(url, {
    onnotice: () => {},
    ...options,
    types: { ...options.types, json, jsonb },
    max: 1,
    max_lifetime: null,
    idle_timeout: 0,
    onclose: () => {
      lost = true;
    },
  });
  const text = new TextDecoder();
  return {
    async query(statement, values) {
      if (lost) throw new Error("the database connection was closed; connect again");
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
