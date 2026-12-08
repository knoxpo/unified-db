// Runs the ORM's operations on PostgreSQL 17 or later, whose tables `udb push` created from
// the same schema file. One connection, one request at a time, like the native client.
import pg from "pg";
import { parse as parseArray } from "postgres-array";
import { Orm } from "./orm.ts";
import type { Schema } from "./orm.ts";
import { UnifiedDbError, parse, stringify } from "./wire.ts";
import type { Executor, Value } from "./wire.ts";

const invalid = (message: string) => new UnifiedDbError("Invalid", message);
const ident = (name: string) => `"${name.replaceAll('"', '""')}"`;
const pad = (n: number | bigint, width: number) => String(n).padStart(width, "0");

/** Built-in type OIDs by the wire value they become. Anything else is looked up once. */
const KINDS: Record<number, string> = {
  16: "Bool", 20: "Int", 21: "Int", 23: "Int", 26: "Int", 700: "Float", 701: "Float", 1700: "Decimal",
  17: "Bytes", 2950: "Uuid", 1114: "Timestamp", 1184: "Timestamp", 1082: "Date", 1083: "Time",
  1186: "Interval", 114: "Json", 3802: "Json",
};

function fraction(digits: string | undefined): bigint {
  return BigInt((digits ?? "").padEnd(6, "0").slice(0, 6) || "0");
}
/** Microseconds as `HH:MM:SS.ffffff`. */
function clock(micros: bigint): string {
  const seconds = micros / 1_000_000n;
  return `${pad(seconds / 3600n, 2)}:${pad((seconds / 60n) % 60n, 2)}:${pad(seconds % 60n, 2)}.${pad(micros % 1_000_000n, 6)}`;
}

/** A wire value as a query parameter in PostgreSQL's text form. */
function param(value: Value): unknown {
  if (value === "Null" || value === null || value === undefined) return null;
  const [tag, item] = Object.entries(value)[0] as [string, any];
  switch (tag) {
    case "Int":
      return String(item);
    case "Decimal": {
      const coefficient = BigInt(item.coefficient);
      const digits = pad(coefficient < 0n ? -coefficient : coefficient, Number(item.scale) + 1);
      const at = digits.length - Number(item.scale);
      return `${coefficient < 0n ? "-" : ""}${digits.slice(0, at)}${at < digits.length ? "." + digits.slice(at) : ""}`;
    }
    case "Bytes":
      return Buffer.from(item);
    case "Uuid":
      return Buffer.from(item).toString("hex");
    case "Timestamp": {
      const micros = BigInt(item);
      const rest = ((micros % 1000n) + 1000n) % 1000n;
      const date = new Date(Number((micros - rest) / 1000n));
      if (Number.isNaN(date.getTime())) throw invalid("timestamp out of range");
      return `${date.toISOString().slice(0, -1)}${pad(rest, 3)}Z`;
    }
    case "Date":
      return new Date(Number(item) * 86_400_000).toISOString().slice(0, 10);
    case "Time":
      return clock(BigInt(item));
    case "Interval":
      return `${item.months} months ${item.micros} microseconds`;
    case "Json":
      return stringify(item);
    case "Array":
      return (item as Value[]).map(param);
    case "File":
      throw invalid("File values are not supported on PostgreSQL");
    default:
      return item;
  }
}

/** PostgreSQL's text output as a wire value. The session runs in UTC with ISO styles. */
function value(kind: string, text: string): Value {
  const bad = () => new UnifiedDbError("Protocol", `cannot read ${kind} value ${text}`);
  switch (kind) {
    case "Bool":
      return { Bool: text === "t" };
    case "Int":
      return { Int: BigInt(text) };
    case "Float":
      return { Float: Number(text) };
    case "Decimal": {
      const match = /^(-?)(\d+)(?:\.(\d+))?$/.exec(text);
      if (!match) throw bad();
      return { Decimal: { coefficient: BigInt(`${match[1]}${match[2]}${match[3] ?? ""}`), scale: (match[3] ?? "").length } };
    }
    case "Bytes":
      return { Bytes: [...Buffer.from(text.slice(2), "hex")] };
    case "Uuid":
      return { Uuid: [...Buffer.from(text.replaceAll("-", ""), "hex")] };
    case "Timestamp": {
      // ponytail: years before 0100 and BC dates are refused, not read.
      const m = /^(\d{4})-(\d\d)-(\d\d) (\d\d):(\d\d):(\d\d)(?:\.(\d+))?(?:\+00)?$/.exec(text);
      if (!m || Number(m[1]) < 100) throw bad();
      const ms = Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]);
      return { Timestamp: BigInt(ms) * 1000n + fraction(m[7]) };
    }
    case "Date": {
      const m = /^(\d{4})-(\d\d)-(\d\d)$/.exec(text);
      if (!m || Number(m[1]) < 100) throw bad();
      return { Date: Date.UTC(+m[1], +m[2] - 1, +m[3]) / 86_400_000 };
    }
    case "Time": {
      const m = /^(\d\d):(\d\d):(\d\d)(?:\.(\d+))?$/.exec(text);
      if (!m) throw bad();
      return { Time: BigInt((+m[1] * 60 + +m[2]) * 60 + +m[3]) * 1_000_000n + fraction(m[4]) };
    }
    case "Interval": {
      const m = /^P(?:(-?\d+)Y)?(?:(-?\d+)M)?(?:(-?\d+)D)?(?:T(?:(-?\d+)H)?(?:(-?\d+)M)?(?:(-?)(\d+)(?:\.(\d+))?S)?)?$/.exec(text);
      if (!m) throw bad();
      const n = (digits: string | undefined) => BigInt(digits ?? "0");
      const seconds = (n(m[7]) * 1_000_000n + fraction(m[8])) * (m[6] === "-" ? -1n : 1n);
      return {
        Interval: {
          months: Number(n(m[1]) * 12n + n(m[2])),
          micros: ((n(m[3]) * 24n + n(m[4])) * 60n + n(m[5])) * 60_000_000n + seconds,
        },
      };
    }
    case "Json":
      return { Json: parse(text) };
    case "Vector":
      // pgvector writes `[1,2.5,3]`, which is also JSON.
      return { Array: (JSON.parse(text) as number[]).map((n) => ({ Float: n })) };
    default:
      return { Text: text };
  }
}

function nested(kind: string, items: unknown): Value {
  if (items === null) return "Null";
  return Array.isArray(items) ? { Array: items.map((item) => nested(kind, item)) } : value(kind, items as string);
}

/** A JSON path of plain members and array positions, as a `jsonb_set` path. */
function jsonPath(path: string): string[] {
  const steps = [...path.matchAll(/\.([A-Za-z_]\w*)|\[(\d+)\]/g)];
  if (!path.startsWith("$") || steps.map((s) => s[0]).join("") !== path.slice(1) || steps.length === 0) {
    throw invalid(`JSON path ${path} is not supported on PostgreSQL: use $.member and [index] steps`);
  }
  return steps.map((step) => step[1] ?? step[2]);
}

export class PgExecutor implements Executor {
  private readonly client: pg.Client;
  private readonly models: any[];
  /** Wire kind by type OID for types looked up in `pg_type`; a trailing `[]` marks an array. */
  private readonly kinds = new Map<number, string>(
    Object.entries(KINDS).map(([oid, kind]) => [Number(oid), kind]),
  );
  private transactions = 0;

  private constructor(client: pg.Client, schema: Schema) {
    this.client = client;
    this.models = schema.models;
  }
  /**
   * `url` is a PostgreSQL connection URL. `schema` is the generated client's `SCHEMA`. With
   * `tenant`, the tables of `@@tenant` models are that tenant's (schema `t_<tenant>`).
   */
  static async connect(url: string, schema: Schema | string, options: { tenant?: string } = {}): Promise<PgExecutor> {
    const tenant = options.tenant;
    if (tenant !== undefined && !/^[a-z][a-z0-9_]{0,39}$/.test(tenant)) {
      throw invalid("tenant: use 1 to 40 lowercase letters, digits and underscores, starting with a letter");
    }
    // Every value arrives as text and is read here, so 64-bit integers stay exact.
    const types = { getTypeParser: () => (text: string) => text };
    const client = new pg.Client({ connectionString: url, types } as pg.ClientConfig);
    client.on("error", () => {});
    await client.connect();
    await client.query("SET TIME ZONE 'UTC'; SET datestyle = 'ISO'; SET intervalstyle = 'iso_8601'; SET bytea_output = 'hex'");
    if (tenant !== undefined) await client.query("SELECT set_config('search_path', $1, false)", [`"t_${tenant}", public`]);
    return new PgExecutor(client, typeof schema === "string" ? parse(schema) : schema);
  }
  close(): void {
    void this.client.end().catch(() => {});
  }

  private async query(text: string, values: unknown[] = []): Promise<{ columns: string[]; rows: Value[][]; affected: number }> {
    let result: pg.QueryArrayResult<(string | null)[]>;
    try {
      result = await this.client.query({ text, values, rowMode: "array" });
    } catch (error) {
      const state = (error as { code?: unknown }).code;
      const message = (error as Error).message;
      if (typeof state !== "string" || !/^[0-9A-Z]{5}$/.test(state)) throw new UnifiedDbError("Transport", message);
      const code = state.startsWith("23") ? "Constraint" : state === "40001" || state === "40P01" ? "Conflict" : "Validation";
      throw new UnifiedDbError(code, `${message} (SQLSTATE ${state})`);
    }
    const oids = result.fields.map((field) => field.dataTypeID);
    const unknown = [...new Set(oids.filter((oid) => !this.kinds.has(oid)))];
    if (unknown.length > 0) {
      const found = await this.client.query({
        text: "SELECT oid, typelem, typcategory, typname FROM pg_type WHERE oid = ANY($1::oid[])",
        values: [unknown],
        rowMode: "array",
      });
      const elements = found.rows.filter((row) => row[2] === "A").map((row) => Number(row[1]));
      const missing = elements.filter((oid) => !KINDS[oid]);
      // An array of enums or another text-like type reads as text elements.
      for (const oid of missing) this.kinds.set(oid, "Text");
      for (const row of found.rows) {
        const kind = row[2] === "A" ? `${this.kinds.get(Number(row[1]))}[]` : row[3] === "vector" ? "Vector" : "Text";
        this.kinds.set(Number(row[0]), kind);
      }
    }
    const kinds = oids.map((oid) => this.kinds.get(oid) ?? "Text");
    const rows = result.rows.map((row) =>
      row.map((text, i) => {
        if (text === null) return "Null";
        const kind = kinds[i];
        return kind.endsWith("[]") ? nested(kind.slice(0, -2), parseArray(text)) : value(kind, text);
      }),
    );
    return { columns: result.fields.map((field) => field.name), rows, affected: result.rowCount ?? 0 };
  }
  private async records(text: string, values: unknown[]): Promise<Record<string, Value>[]> {
    const { columns, rows } = await this.query(text, values);
    return rows.map((row) => Object.fromEntries(row.map((item, i) => [columns[i], item])));
  }

  private model(canonical: string): any {
    const found = this.models.find((m) => (m.namespace === "public" ? m.table : `${m.namespace}.${m.table}`) === canonical);
    if (!found) throw invalid(`unknown table ${canonical}`);
    return found;
  }
  private named(name: string): any {
    return this.models.find((m) => m.name === name);
  }
  /** A tenant table has no schema: the search path set by `connect`'s `tenant` picks it. */
  private table(model: any): string {
    return model.tenant ? ident(model.table) : `${ident(model.namespace)}.${ident(model.table)}`;
  }
  private columns(model: any, fields: string[]): string[] {
    return fields.map((name) => ident(model.fields.find((f: any) => f.name === name).kind.Scalar.column));
  }

  async execute(_transaction: unknown, operation: any): Promise<any> {
    if (operation === "Begin") {
      // One snapshot for the whole transaction; a write conflict is thrown as `Conflict`.
      await this.query("BEGIN ISOLATION LEVEL REPEATABLE READ");
      return { Transaction: ++this.transactions };
    }
    if (operation === "Commit") {
      await this.query("COMMIT");
      return { Receipt: {} };
    }
    if (operation === "Rollback") {
      await this.query("ROLLBACK");
      return "Ok";
    }
    if (operation?.Sql) return { Rows: await this.query(operation.Sql.query, operation.Sql.params.map(param)) };
    if (operation?.Traverse) return { Records: await this.traverse(operation.Traverse) };
    if (operation?.Search) return { Search: await this.search(operation.Search) };
    if (operation?.PatchJson) return this.patchJson(operation.PatchJson);
    throw invalid(`operation ${typeof operation === "string" ? operation : Object.keys(operation ?? {})[0]} is not supported on PostgreSQL`);
  }

  /** Breadth-first over the edge table, nearest records first, never the start when both ends are one model. */
  private traverse(args: { table: string; start: Value[]; hops: number; inbound: boolean }): Promise<Record<string, Value>[]> {
    const edgeModel = this.model(args.table);
    const edge = edgeModel.edge;
    if (!edge) throw invalid("edge table required");
    if (args.hops > 8) throw new UnifiedDbError("ResourceLimit", "graph hops");
    const [near, far] = args.inbound ? [edge.to_fields, edge.from_fields] : [edge.from_fields, edge.to_fields];
    const reached = this.named(args.inbound ? edge.from_model : edge.to_model);
    const [from, to] = [this.columns(edgeModel, near), this.columns(edgeModel, far)];
    const key = this.columns(reached, reached.primary_key);
    const keys = to.map((_, i) => `k${i}`);
    const start = keys.map((_, i) => `$${i + 1}`);
    // Between two models a reached key may equal the start key without being the start.
    const skipStart = edge.from_model === edge.to_model ? `WHERE (${keys.map((k) => `r.${k}`).join(", ")}) <> (${start.join(", ")})\n` : "";
    const sql = `WITH RECURSIVE reach(${keys.join(", ")}, depth) AS (
  SELECT ${to.map((c) => `e.${c}`).join(", ")}, 1 FROM ${this.table(edgeModel)} e
  WHERE (${from.map((c) => `e.${c}`).join(", ")}) = (${start.join(", ")}) AND $${keys.length + 1} >= 1
  UNION
  SELECT ${to.map((c) => `e.${c}`).join(", ")}, r.depth + 1 FROM ${this.table(edgeModel)} e
  JOIN reach r ON (${from.map((c) => `e.${c}`).join(", ")}) = (${keys.map((k) => `r.${k}`).join(", ")})
  WHERE r.depth < $${keys.length + 1}
)
SELECT t.* FROM ${this.table(reached)} t
JOIN (SELECT ${keys.join(", ")}, min(depth) AS depth FROM reach GROUP BY ${keys.join(", ")}) r
  ON (${key.map((c) => `t.${c}`).join(", ")}) = (${keys.map((k) => `r.${k}`).join(", ")})
${skipStart}ORDER BY r.depth, ${key.map((c) => `t.${c}`).join(", ")}`;
    return this.records(sql, [...args.start.map(param), args.hops]);
  }

  /**
   * `query` is PostgreSQL's web search syntax (words, "phrases", `or`, `-word`), not the
   * native engine's query language, and the score is `ts_rank`, not BM25.
   */
  private async search(args: { table: string; index: string; query: string; limit: number }): Promise<{ row: Record<string, Value>; score: number }[]> {
    const model = this.model(args.table);
    const index = model.search.find((s: any) => s.name === args.index);
    if (!index) throw invalid(`no search index ${args.index}`);
    // The same expression `udb push` indexed: weights are classes A to D in descending order.
    const name = index.analyzer.replace(/_v\d+$/, "");
    const config = `'${(name === "unicode" ? "simple" : name).replaceAll("'", "''")}'`;
    const weights: number[] = [...new Set<number>(index.fields.map((f: [string, number]) => f[1]))].sort((a, b) => b - a);
    const document = index.fields
      .map(([field, weight]: [string, number]) =>
        `setweight(to_tsvector(${config}, coalesce(${this.columns(model, [field])[0]}, '')), '${"ABCD"[weights.indexOf(weight)]}')`)
      .join(" || ");
    // ts_rank takes weights in D, C, B, A order, each at most 1.
    const scale = ["A", "B", "C", "D"].map((_, i) => (weights[i] ?? 0) / weights[0]).reverse();
    const sql = `SELECT ts_rank('{${scale.join(",")}}', (${document}), q)::float8 AS "__score", t.*
FROM ${this.table(model)} t, websearch_to_tsquery(${config}, $1) q
WHERE (${document}) @@ q
ORDER BY 1 DESC, ${this.columns(model, model.primary_key).join(", ")} LIMIT $2`;
    const hits = await this.records(sql, [args.query, args.limit]);
    return hits.map(({ __score, ...row }) => ({ row, score: (__score as { Float: number }).Float }));
  }

  private async patchJson(args: { table: string; key: Value[]; field: string; path: string; replacement: Value | null }): Promise<string> {
    const model = this.model(args.table);
    const column = ident(args.field);
    const where = this.columns(model, model.primary_key).map((c, i) => `${c} = $${i + 2}`).join(" AND ");
    const replaced = args.replacement === null || args.replacement === "Null";
    const set = replaced ? `${column} #- $1::text[]` : `jsonb_set(${column}, $1::text[], $${args.key.length + 2}::jsonb, true)`;
    const values = [jsonPath(args.path), ...args.key.map(param), ...(replaced ? [] : [param(args.replacement!)])];
    await this.query(`UPDATE ${this.table(model)} SET ${column} = ${set} WHERE ${where}`, values);
    return "Ok";
  }
}

/** An ORM over PostgreSQL: `new UnifiedDb(await connect(url, SCHEMA))` with a generated client. */
/** A client over PostgreSQL. With `tenant`, `@@tenant` models read and write that tenant's tables. */
export async function connect(url: string, schema: Schema | string, options: { tenant?: string } = {}): Promise<Orm> {
  return new Orm(await PgExecutor.connect(url, schema, options), schema);
}
