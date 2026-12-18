// udb:owned bca8d2276ee21a68 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// Runs the ORM's operations on PostgreSQL 17 or later, whose tables `udb push` created from
// the same schema file. Driver-free: every statement goes through an Adapter (see
// ../adapters), which sends text and returns text, and this file reads PostgreSQL's text
// forms itself, so 64-bit integers, decimals and microseconds stay exact on every driver.
// One connection, one request at a time, like the native client.
import { Orm } from "./orm.ts";
import type { Schema } from "./orm.ts";
import { UnifiedDbError, model, parse, stringify } from "./values.ts";
import type { Executor, Type, Value } from "./values.ts";

/** A statement's result: column names and type OIDs, each value in PostgreSQL's text form. */
export interface Result {
  columns: { name: string; type: number }[];
  rows: (string | null)[][];
  /** Rows the statement inserted, updated or deleted, or returned. */
  affected: number;
}

/**
 * What a database driver provides: one connection that runs one statement at a time.
 * Parameters arrive as PostgreSQL text (or null); every value comes back as text. A failed
 * statement throws an error whose `code` is the five-character SQLSTATE.
 */
export interface Adapter {
  query(sql: string, params: (string | null)[]): Promise<Result>;
  close(): Promise<void>;
}

const invalid = (message: string) => new UnifiedDbError("Invalid", message);
const ident = (name: string) => `"${name.replaceAll('"', '""')}"`;
const pad = (n: number | bigint, width: number) => String(n).padStart(width, "0");
const toHex = (bytes: ArrayLike<number>) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
function fromHex(hex: string): number[] {
  if (hex.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(hex)) throw new UnifiedDbError("Protocol", `bad hex ${hex}`);
  const out: number[] = [];
  for (let i = 0; i < hex.length; i += 2) out.push(parseInt(hex.slice(i, i + 2), 16));
  return out;
}

/** A PostgreSQL array literal such as `{1,"a b",NULL,{2,3}}`, as nested arrays of text. */
export function parseArray(text: string): unknown[] {
  let i = 0;
  const fail = () => new UnifiedDbError("Protocol", `cannot read array ${text}`);
  // `[1:2]={…}` names explicit bounds; the elements are what matter.
  if (text.startsWith("[")) i = text.indexOf("=") + 1;
  const list = (): unknown[] => {
    if (text[i++] !== "{") throw fail();
    const out: unknown[] = [];
    if (text[i] === "}") return (i++, out);
    for (;;) {
      if (text[i] === "{") out.push(list());
      else if (text[i] === '"') {
        let item = "";
        for (i++; text[i] !== '"'; i++) {
          if (i >= text.length) throw fail();
          if (text[i] === "\\") i++;
          item += text[i];
        }
        i++;
        out.push(item);
      } else {
        const end = text.slice(i).search(/[,}]/);
        if (end < 0) throw fail();
        const item = text.slice(i, i + end);
        out.push(item === "NULL" ? null : item);
        i += end;
      }
      const next = text[i++];
      if (next === "}") return out;
      if (next !== ",") throw fail();
    }
  };
  const out = list();
  if (i !== text.length) throw fail();
  return out;
}

/** Nested arrays of text as a PostgreSQL array literal; every element quoted. */
function arrayLiteral(items: unknown[]): string {
  const item = (v: unknown): string =>
    v === null ? "NULL" : Array.isArray(v) ? arrayLiteral(v) : `"${String(v).replaceAll("\\", "\\\\").replaceAll('"', '\\"')}"`;
  return `{${items.map(item).join(",")}}`;
}

/**
 * `statement` with each `$n` outside quotes and comments replaced by `values[n - 1]` as a
 * quoted literal, for drivers that cannot bind parameters and still return text (Bun.SQL).
 * Each literal is an escape string, E'…', with every backslash and quote doubled, so it reads
 * the same whatever `standard_conforming_strings` is.
 */
export function inlineParameters(statement: string, values: (string | null)[]): string {
  const literal = (value: string | null) =>
    value === null ? "NULL" : `E'${value.replaceAll("\\", "\\\\").replaceAll("'", "''")}'`;
  // Sticky patterns tried at each position: what is copied as it is, then a placeholder.
  const skips = [
    /'(?:[^']|'')*'/y, // a string
    /"(?:[^"]|"")*"/y, // a quoted name
    /--[^\n]*/y, // a comment
    /\/\*[\s\S]*?\*\//y, // a block comment
    /\$([A-Za-z_]\w*)?\$[\s\S]*?\$\1\$/y, // a dollar-quoted string
  ];
  const placeholder = /\$(\d+)/y;
  let out = "";
  let i = 0;
  scan: while (i < statement.length) {
    for (const skip of skips) {
      skip.lastIndex = i;
      const found = skip.exec(statement);
      if (found) {
        out += found[0];
        i += found[0].length;
        continue scan;
      }
    }
    placeholder.lastIndex = i;
    const place = placeholder.exec(statement);
    if (place && !/[\w$]/.test(statement[i - 1] ?? "")) {
      const n = Number(place[1]);
      if (n < 1 || n > values.length) throw invalid(`no value for $${n}`);
      out += literal(values[n - 1]);
      i += place[0].length;
      continue;
    }
    out += statement[i++];
  }
  return out;
}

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

/** A wire value in PostgreSQL's text form; an array as nested arrays of text. */
function text(value: Value): unknown {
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
      return `\\x${toHex(item)}`;
    case "Uuid":
      return toHex(item);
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
      return (item as Value[]).map(text);
    case "File":
      throw invalid("File values are not supported on PostgreSQL");
    default:
      return String(item);
  }
}

/** A wire value as a query parameter: PostgreSQL text, an array as an array literal. */
function param(value: Value): string | null {
  const out = text(value);
  return Array.isArray(out) ? arrayLiteral(out) : (out as string | null);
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
      return { Bytes: fromHex(text.slice(2)) };
    case "Uuid":
      return { Uuid: fromHex(text.replaceAll("-", "")) };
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

/**
 * The wire kind a column of schema type `type` reads as: the one its type OID gives a plain
 * read. A declared type, or a list of one, is a JSON column; other lists are arrays.
 */
function kindOf(type: Type): string {
  let base = type;
  while (typeof base === "object" && "Array" in base) base = base.Array;
  if (typeof base === "object" && "Composite" in base) return "Json";
  const kind =
    typeof base === "string"
      ? base
      : "Decimal" in base
        ? "Decimal"
        : "Vector" in base
          ? "Vector"
          : "TimestampP" in base
            ? "Timestamp"
            : "TimeP" in base
              ? "Time"
              : "Text";
  if (kind === "File" || (typeof base === "object" && "Unsupported" in base)) throw invalid("this type is not read from text");
  return base === type ? kind : `${kind}[]`;
}

/** A JSON path of plain members and array positions, as a `jsonb_set` path. */
function jsonPath(path: string): string[] {
  const steps = [...path.matchAll(/\.([A-Za-z_]\w*)|\[(\d+)\]/g)];
  if (!path.startsWith("$") || steps.map((s) => s[0]).join("") !== path.slice(1) || steps.length === 0) {
    throw invalid(`JSON path ${path} is not supported on PostgreSQL: use $.member and [index] steps`);
  }
  return steps.map((step) => step[1] ?? step[2]);
}

export class PostgresExecutor implements Executor {
  private readonly adapter: Adapter;
  private readonly models: any[];
  /** Wire kind by type OID for types looked up in `pg_type`; a trailing `[]` marks an array. */
  private readonly kinds = new Map<number, string>(
    Object.entries(KINDS).map(([oid, kind]) => [Number(oid), kind]),
  );
  private transactions = 0;

  private constructor(adapter: Adapter, schema: Schema) {
    this.adapter = adapter;
    this.models = schema.models;
  }
  /**
   * Prepares the adapter's connection: UTC and ISO text forms, which `value` reads. With
   * `tenant`, the tables of `@@tenant` models are that tenant's (schema `t_<tenant>`).
   */
  static async connect(adapter: Adapter, schema: Schema | string, options: { tenant?: string } = {}): Promise<PostgresExecutor> {
    try {
      return await PostgresExecutor.prepare(adapter, schema, options.tenant);
    } catch (error) {
      // The connection is ours until we return it: a refused one must not stay open.
      await adapter.close().catch(() => {});
      throw error;
    }
  }
  private static async prepare(adapter: Adapter, schema: Schema | string, tenant: string | undefined): Promise<PostgresExecutor> {
    if (tenant !== undefined && !/^[a-z][a-z0-9_]{0,39}$/.test(tenant)) {
      throw invalid("tenant: use 1 to 40 lowercase letters, digits and underscores, starting with a letter");
    }
    const executor = new PostgresExecutor(adapter, typeof schema === "string" ? model(schema) : schema);
    for (const setting of ["SET TIME ZONE 'UTC'", "SET datestyle = 'ISO'", "SET intervalstyle = 'iso_8601'", "SET bytea_output = 'hex'"]) {
      await executor.query(setting);
    }
    if (tenant !== undefined) {
      // PostgreSQL skips a search path schema that does not exist, which would send tenant
      // tables to public: refuse a tenant without one.
      const found = await executor.run("SELECT (to_regnamespace($1) IS NOT NULL)::text", [`t_${tenant}`]);
      if (found.rows[0]?.[0] !== "true") {
        throw invalid(`tenant ${tenant} has no schema; create it with udb push --tenant ${tenant}`);
      }
      // For the whole session: an adapter is one dedicated connection, never a shared pool.
      await executor.query("SELECT set_config('search_path', $1, false)", [`"t_${tenant}", public`]);
    }
    return executor;
  }
  close(): void {
    void this.adapter.close().catch(() => {});
  }
  /** Reads columns of schema type `type` from their text form, as `query` reads one by type OID. */
  textReader(type: Type): (text: string | null) => Value {
    const kind = kindOf(type);
    // A boolean cast to text is `true`; the type's own output, and an array's elements, `t`.
    if (kind === "Bool") return (text) => (text === null ? "Null" : { Bool: text === "true" || text === "t" });
    if (kind.endsWith("[]")) return (text) => (text === null ? "Null" : nested(kind.slice(0, -2), parseArray(text)));
    return (text) => (text === null ? "Null" : value(kind, text));
  }

  private async run(text: string, values: (string | null)[]): Promise<Result> {
    try {
      return await this.adapter.query(text, values);
    } catch (error) {
      if (error instanceof UnifiedDbError) throw error;
      const state = (error as { code?: unknown }).code;
      const message = (error as Error).message;
      if (typeof state !== "string" || !/^[0-9A-Z]{5}$/.test(state)) throw new UnifiedDbError("Transport", message);
      const code = state.startsWith("23") ? "Constraint" : state === "40001" || state === "40P01" ? "Conflict" : "Validation";
      throw new UnifiedDbError(code, `${message} (SQLSTATE ${state})`);
    }
  }
  private async query(text: string, values: (string | null)[] = []): Promise<{ columns: string[]; rows: Value[][]; affected: number }> {
    const result = await this.run(text, values);
    const oids = result.columns.map((column) => column.type);
    const unknown = [...new Set(oids.filter((oid) => !this.kinds.has(oid)))];
    if (unknown.length > 0) {
      const found = await this.run(
        "SELECT oid::text, typelem::text, typcategory::text, typname::text FROM pg_type WHERE oid = ANY($1::oid[])",
        [arrayLiteral(unknown.map(String))],
      );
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
    return { columns: result.columns.map((column) => column.name), rows, affected: result.affected };
  }
  private async records(text: string, values: (string | null)[]): Promise<Record<string, Value>[]> {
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
    return this.records(sql, [...args.start.map(param), String(args.hops)]);
  }

  /**
   * `query` is PostgreSQL's web search syntax (words, "phrases", `or`, `-word`), and the
   * score is `ts_rank`, not BM25.
   */
  private async search(args: {
    table: string;
    index: string;
    query: string;
    limit: number;
    /** A field the rows must hold this value in, as text: the shard key of a limited client. */
    only?: { field: string; text: string };
  }): Promise<{ row: Record<string, Value>; score: number }[]> {
    const model = this.model(args.table);
    const index = model.search.find((s: any) => s.name === args.index);
    if (!index) throw invalid(`no search index ${args.index}`);
    // The same expression `udb push` indexed: weights are classes A to D in descending order.
    const name = index.analyzer.replace(/_v\d+$/, "");
    const config = `'${(name === "unicode" ? "simple" : name).replaceAll("'", "''")}'`;
    const weights: number[] = [...new Set<number>(index.fields.map((f: [string, number]) => f[1]))].sort((a, b) => b - a);
    // A stored document is its column; otherwise the expression itself.
    const document = index.stored
      ? `t.${ident(index.stored)}`
      : index.fields
          .map(([field, weight]: [string, number]) =>
            `setweight(to_tsvector(${config}, coalesce(${this.columns(model, [field])[0]}, '')), '${"ABCD"[weights.indexOf(weight)]}')`)
          .join(" || ");
    // ts_rank takes weights in D, C, B, A order, each at most 1.
    const scale = ["A", "B", "C", "D"].map((_, i) => (weights[i] ?? 0) / weights[0]).reverse();
    // The model's own columns: a stored document is not one of its fields.
    const own = model.fields.filter((f: any) => "Scalar" in f.kind).map((f: any) => `t.${ident(f.kind.Scalar.column)}`);
    const sql = `SELECT ts_rank('{${scale.join(",")}}', (${document}), q)::float8 AS "__score", ${own.join(", ")}
FROM ${this.table(model)} t, websearch_to_tsquery(${config}, $1) q
WHERE (${document}) @@ q${args.only ? ` AND t.${this.columns(model, [args.only.field])[0]} = $3` : ""}
ORDER BY 1 DESC, ${this.columns(model, model.primary_key).join(", ")} LIMIT $2`;
    const hits = await this.records(sql, [args.query, String(args.limit), ...(args.only ? [args.only.text] : [])]);
    return hits.map(({ __score, ...row }) => ({ row, score: (__score as { Float: number }).Float }));
  }

  private async patchJson(args: { table: string; key: Value[]; field: string; path: string; replacement: Value | null }): Promise<string> {
    const model = this.model(args.table);
    const column = ident(args.field);
    const where = this.columns(model, model.primary_key).map((c, i) => `${c} = $${i + 2}`).join(" AND ");
    const replaced = args.replacement === null || args.replacement === "Null";
    const set = replaced ? `${column} #- $1::text[]` : `jsonb_set(${column}, $1::text[], $${args.key.length + 2}::jsonb, true)`;
    const values = [arrayLiteral(jsonPath(args.path)), ...args.key.map(param), ...(replaced ? [] : [param(args.replacement!)])];
    await this.query(`UPDATE ${this.table(model)} SET ${column} = ${set} WHERE ${where}`, values);
    return "Ok";
  }
}

/**
 * An ORM over PostgreSQL through `adapter`. The generated client wraps it:
 * `createClient(nodePostgres(url))`. With `tenant`, `@@tenant` models read and write that
 * tenant's tables. With `strictShards`, a query on a `@@shard(key:)` model that does not pin the key
 * is refused instead of warned about.
 */
export async function connect(
  adapter: Adapter,
  schema: Schema | string,
  options: {
    tenant?: string;
    strictShards?: boolean;
    /** A connection to each standby the schema's `cluster` block lets clients read from, by its name. */
    standbys?: Record<string, Adapter | Promise<Adapter> | undefined>;
    /** A connection to the block's `reader` endpoint. */
    reader?: Adapter | Promise<Adapter>;
  } = {},
): Promise<Orm> {
  const primary = await PostgresExecutor.connect(adapter, schema, options);
  const orm = new Orm(primary, schema);
  orm.strictShards = options.strictShards ?? false;
  const cluster = orm.schema.datasource?.cluster;
  const declared = (cluster?.standbys ?? []).filter((s) => s.routed);
  const given = Object.entries(options.standbys ?? {}).filter(([, value]) => value !== undefined);
  if (given.length === 0 && options.reader === undefined) return orm;
  // The smallest bound of the block, or five seconds: what a reader endpoint is held to.
  const bounds = (cluster?.standbys ?? []).flatMap((s) => (s.lag_ms === undefined ? [] : [s.lag_ms]));
  const loosest = bounds.length > 0 ? Math.min(...bounds) : 5000;
  const wanted: { name: string; lagMs: number; adapter: Adapter | Promise<Adapter> }[] = [];
  for (const [name, value] of given) {
    const found = declared.find((s) => s.name === name);
    if (!found) throw invalid(`standbys: the schema's cluster block has no standby \`${name}\` with a url`);
    wanted.push({ name, lagMs: found.lag_ms ?? 5000, adapter: value! });
  }
  if (options.reader !== undefined) {
    if (!cluster?.reader) throw invalid("reader: the schema's cluster block has no `reader`");
    wanted.push({ name: "reader", lagMs: loosest, adapter: options.reader });
  }
  const opened: { name: string; client: PostgresExecutor; lagMs: number }[] = [];
  try {
    // A miswired address is refused here, before any call: the primary is not in recovery
    // and every standby is.
    const recovering = async (executor: PostgresExecutor) => {
      const output = await executor.execute(null, { Sql: { query: "SELECT pg_is_in_recovery()::text", params: [] } });
      return (output.Rows.rows[0]?.[0] as { Text?: string })?.Text === "true";
    };
    if (await recovering(primary)) throw invalid("the first adapter is a standby: it must be the primary");
    for (const { name, lagMs, adapter } of wanted) {
      const client = await PostgresExecutor.connect(await adapter, schema, options);
      opened.push({ name, client, lagMs });
      if (!(await recovering(client))) throw invalid(`\`${name}\` is not a standby: it is not in recovery`);
    }
  } catch (error) {
    for (const { client } of opened) client.close();
    primary.close();
    throw error;
  }
  orm.route(opened);
  // Closing the client closes the standbys' connections with the primary's.
  const close = primary.close.bind(primary);
  primary.close = () => {
    for (const { client } of opened) client.close();
    close();
  };
  return orm;
}

