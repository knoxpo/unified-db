// udb:owned 17f41cab9dc9a514 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// The Bun adapter, over Bun's built-in PostgreSQL client: nothing to install. This file is
// yours; change it as you like.
// Usage: const db = await createClient(bunSql(process.env.DATABASE_URL!));
//
// Bun.SQL sends results in binary and exposes no column types, and its parsed values drop
// timestamp microseconds. So statements run over the simple query protocol, whose results are
// text: parameters are written into the statement as E'' literals, whose quotes and
// backslashes are escaped whatever the session's settings. Each distinct statement is described once
// with PREPARE for its result types, and a statement that returns rows is wrapped so the row
// also carries its column names.
// ponytail: a statement costs one extra round trip the first time it is seen (describe), and
// row-returning statements pay a row_to_json per row for the names.
import { SQL } from "bun";
import type { Adapter } from "../runtime/postgres.ts";
import { inlineParameters, parseArray } from "../runtime/postgres.ts";

/** One connection from a PostgreSQL URL. */
export async function bunSql(url: string): Promise<Adapter> {
  // The runtime sets the session up once (time zone, text styles, a tenant's search path).
  // Bun would quietly open a new connection without that setup when the first one idles out,
  // ages out or drops, so there is one connection, never recycled, and once it closes every
  // later query fails instead.
  let lost = false;
  const sql = new SQL({
    url,
    max: 1,
    idleTimeout: 0,
    maxLifetime: 0,
    onclose: () => {
      lost = true;
    },
  });
  const text = new TextDecoder();
  // Bun keeps the SQLSTATE in `errno`; the runtime reads it from `code`.
  const run = (statement: string, raw = false): Promise<any> => {
    if (lost) return Promise.reject(new Error("the database connection was closed; connect again"));
    const query = sql.unsafe(statement).simple();
    return (raw ? query.raw() : query).catch((error: { errno?: unknown; message?: string }) => {
      throw typeof error.errno === "string"
        ? Object.assign(new Error(error.message), { code: error.errno })
        : error;
    });
  };
  // Result type OIDs by statement text; null when it returns no rows.
  const described = new Map<string, number[] | null>();
  let next = 0;
  const describe = async (statement: string): Promise<number[] | null> => {
    const known = described.get(statement);
    if (known !== undefined) return known;
    let types: number[] | null = null;
    if (/^\s*(select|with|insert|update|delete|values|merge|table)\b/i.test(statement)) {
      const name = `udb_describe_${next++}`;
      await run(`PREPARE ${name} AS ${statement}`);
      try {
        const [row]: any = await sql.unsafe(
          "SELECT result_types::oid[]::text AS types FROM pg_prepared_statements WHERE name = $1",
          [name],
        );
        types = row?.types ? (parseArray(row.types) as string[]).map(Number) : null;
      } finally {
        await run(`DEALLOCATE ${name}`);
      }
    }
    if (described.size >= 512) described.clear();
    described.set(statement, types);
    return types;
  };
  return {
    async query(statement, values) {
      statement = statement.trim().replace(/;$/, "");
      const types = await describe(statement);
      const inlined = inlineParameters(statement, values);
      if (types === null) {
        const result: any = await run(inlined);
        return { columns: [], rows: [], affected: result.count ?? 0 };
      }
      const raw: any[] = await run(
        `WITH "__udb" AS MATERIALIZED (${inlined}) SELECT (SELECT array_agg(k)::text FROM json_object_keys(row_to_json("__udb")) k), "__udb".* FROM "__udb"`,
        true,
      );
      const decoded = raw.map((row: any[]) => row.map((v) => (v === null ? null : text.decode(v))));
      const names = decoded.length > 0 ? (parseArray(decoded[0][0]!) as string[]) : [];
      return {
        columns: types.map((type, i) => ({ name: names[i] ?? "", type })),
        rows: decoded.map((row) => row.slice(1)),
        affected: decoded.length,
      };
    },
    close: () => sql.close(),
  };
}
