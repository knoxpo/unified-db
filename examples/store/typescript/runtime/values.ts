// udb:owned cd14e35c7497b4d0 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// Values, errors and JSON shared by the runtime and every adapter. Portable: no Node or Bun
// APIs, only what modern JavaScript runtimes all provide.
/** Every failure this package raises. `code` is a database error name or one of ours. */
export class UnifiedDbError extends Error {
  /**
   * A database error (`Conflict`, `Constraint`, `Denied`, `Validation`, …) or `Transport`,
   * `Protocol`, `Configuration`, `CommitUnknown`, `NotFound`, `Invalid`.
   */
  readonly code: string;
  /** Set when the request's outcome is unknown; reconcile it, never replay it blind. */
  readonly requestId?: string;
  /** Set on `Busy`: the server ran none of the request and suggests this wait. */
  readonly retryAfterMs?: number;
  constructor(code: string, message?: string, requestId?: string) {
    super(message ? `${code}: ${message}` : code);
    this.name = "UnifiedDbError";
    this.code = code;
    this.requestId = requestId;
  }
}

// Integers on the wire are exact and may exceed 2^53, so numbers are read from and written
// as source text. Both hooks are standard (JSON.parse source text access).
const J = JSON as unknown as {
  parse(text: string, reviver: (key: string, value: unknown, context?: { source?: string }) => unknown): unknown;
  rawJSON(text: string): unknown;
};
if (typeof J.rawJSON !== "function" || J.parse("1", (_k, _v, context) => context?.source) !== "1") {
  throw new Error("the unified-db runtime needs JSON.rawJSON and JSON.parse source access (Node 22+, Bun 1.2+)");
}

/** JSON text to values. An integer too large for a number becomes a bigint. */
/** The version of the embedded schema model this runtime reads. */
export const MODEL_VERSION = 1;

/**
 * A generated client's `SCHEMA`. Its version must be the one this runtime reads: the client
 * file is regenerated on every `udb generate` and these runtime files are not, so the two
 * can come from different versions of `udb`.
 */
export function model(text: string): any {
  const out = parse(text);
  if (out?.version !== MODEL_VERSION) {
    throw new Error(
      `the generated client embeds schema model version ${out?.version ?? "none"} and this runtime reads version ${MODEL_VERSION}: run \`udb generate --upgrade-runtime\``,
    );
  }
  return out;
}

export function parse(text: string): any {
  return J.parse(text, (_key, value, context) =>
    typeof value === "number" &&
    !Number.isSafeInteger(value) &&
    context?.source !== undefined &&
    /^-?\d+$/.test(context.source)
      ? BigInt(context.source)
      : value,
  );
}
/** Values to JSON text. A bigint is written as a plain number of any size. */
export function stringify(value: unknown): string {
  return JSON.stringify(value, (_key, item) => {
    if (typeof item === "bigint") return J.rawJSON(item.toString());
    if (typeof item === "number" && !Number.isFinite(item)) {
      throw new UnifiedDbError("Invalid", "a non-finite number cannot be sent");
    }
    return item;
  });
}

/** A value in its wire form: `"Null"` or a single-key object such as `{ Int: 5 }`. */
export type Value = "Null" | { [tag: string]: unknown };
export interface Decimal {
  /** The value is `coefficient / 10^scale`. */
  coefficient: bigint;
  scale: number;
}
export interface Interval {
  months: number;
  micros: bigint;
}
/** Any JSON value. Integers beyond 2^53 are bigints. */
export type Json = unknown;
export type IntInput = bigint | number;
/** Microseconds since the Unix epoch, or a `Date` (millisecond precision). */
export type TimestampInput = bigint | Date;

/** A schema model type as `schema.json` spells it. */
export type Type =
  | "Bool"
  | "Int"
  | "Float"
  | "Text"
  | "Bytes"
  | "File"
  | "Uuid"
  | "Timestamp"
  | "Date"
  | "Time"
  | "Interval"
  | "Json"
  | { Decimal: unknown }
  | { Varchar: unknown }
  | { Vector: number }
  | { TimestampP: number }
  | { TimeP: number }
  | { Enum: string }
  | { Composite: string }
  | { Array: Type }
  | { Unsupported: unknown };

const invalid = (message: string) => new UnifiedDbError("Invalid", message);

function int(value: unknown, what: string): bigint {
  if (typeof value === "number" && Number.isSafeInteger(value)) return BigInt(value);
  if (typeof value === "bigint" && BigInt.asIntN(64, value) === value) return value;
  throw invalid(`${what}: expected a 64-bit integer (a bigint or a safe integer number)`);
}
function uuidBytes(text: unknown, what: string): number[] {
  const hex = typeof text === "string" ? text.replaceAll("-", "") : "";
  if (!/^[0-9a-fA-F]{32}$/.test(hex)) throw invalid(`${what}: expected a UUID string`);
  return Array.from({ length: 16 }, (_, i) => parseInt(hex.slice(i * 2, i * 2 + 2), 16));
}
function uuidText(bytes: number[]): string {
  const hex = bytes.map((b) => Number(b).toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/** A JavaScript value to its wire form, as the schema type of the field demands. */
export function encode(type: Type, value: unknown, what = "value"): Value {
  if (value === null || value === undefined) return "Null";
  // A declared type, or lists of one, is a single JSON column whose shape the database checks.
  let base = type;
  while (typeof base === "object" && "Array" in base) base = base.Array;
  if (typeof base === "object" && "Composite" in base) return { Json: value };
  const fail = (expected: string) => invalid(`${what}: expected ${expected}`);
  if (typeof type === "object") {
    if ("Array" in type) {
      if (!Array.isArray(value)) throw fail("an array");
      const inner = type.Array;
      return { Array: value.map((item) => encode(inner, item, what)) };
    }
    if ("Decimal" in type) {
      const decimal = value as Partial<Decimal>;
      const scale = decimal.scale;
      if (typeof decimal !== "object" || !Number.isInteger(scale) || scale! < 0) {
        throw fail("{ coefficient, scale }");
      }
      const coefficient =
        typeof decimal.coefficient === "bigint" ? decimal.coefficient : int(decimal.coefficient, what);
      return { Decimal: { coefficient, scale } };
    }
    if ("Unsupported" in type) return value as Value;
    if ("Vector" in type) {
      // Travels as the text pgvector reads, `[1,2.5,3]`; PostgreSQL only.
      const ok = Array.isArray(value) && value.length === type.Vector && value.every((n) => typeof n === "number" && Number.isFinite(n));
      if (!ok) throw fail(`${type.Vector} finite numbers`);
      return { Text: `[${(value as number[]).join(",")}]` };
    }
    // A precision is its base type; the database rounds. Varchar and enum values travel as text.
    type = "TimestampP" in type ? "Timestamp" : "TimeP" in type ? "Time" : "Text";
  }
  switch (type) {
    case "Bool":
      if (typeof value !== "boolean") throw fail("a boolean");
      return { Bool: value };
    case "Int":
      return { Int: int(value, what) };
    case "Float":
      if (typeof value !== "number" || !Number.isFinite(value)) throw fail("a finite number");
      return { Float: value };
    case "Text":
      if (typeof value !== "string") throw fail("a string");
      return { Text: value };
    case "Bytes":
      if (!(value instanceof Uint8Array)) throw fail("a Uint8Array");
      return { Bytes: Array.from(value) };
    case "Uuid":
      return { Uuid: uuidBytes(value, what) };
    case "Timestamp":
      return { Timestamp: value instanceof Date ? int(value.getTime(), what) * 1000n : int(value, what) };
    case "Date":
      if (!Number.isInteger(value)) throw fail("whole days since 1970-01-01");
      return { Date: value };
    case "Time":
      return { Time: int(value, what) };
    case "Interval": {
      const interval = value as Partial<Interval>;
      if (typeof interval !== "object" || !Number.isInteger(interval.months)) throw fail("{ months, micros }");
      return { Interval: { months: interval.months, micros: int(interval.micros, what) } };
    }
    case "Json":
      return { Json: value };
    case "File":
      return value as Value;
  }
}

/** A wire value to JavaScript. File values stay in wire form. */
export function decode(value: Value): unknown {
  if (value === "Null" || value === null || value === undefined) return null;
  const [tag, item] = Object.entries(value)[0] as [string, any];
  switch (tag) {
    case "Int":
    case "Timestamp":
    case "Time":
      return BigInt(item);
    case "Float":
    case "Date":
      return Number(item);
    case "Decimal":
      return { coefficient: BigInt(item.coefficient), scale: Number(item.scale) };
    case "Bytes":
      return Uint8Array.from(item);
    case "Uuid":
      return uuidText(item);
    case "Interval":
      return { months: Number(item.months), micros: BigInt(item.micros) };
    case "Array":
      return (item as Value[]).map(decode);
    case "File":
      return value;
    default:
      // Bool, Text and Json are already JavaScript values.
      return item;
  }
}

/** Anything that can run one wire operation and return its output. */
export interface Executor {
  execute(transaction: unknown, operation: unknown, requestId?: string): Promise<any>;
  /**
   * Reads columns of schema type `type` from their text form (PostgreSQL). A backend that has
   * it runs a read and its whole include tree as one statement; one without it, one statement
   * per relation level.
   */
  textReader?(type: Type): (text: string | null) => Value;
}

export function requestId(): string {
  return globalThis.crypto.randomUUID();
}
