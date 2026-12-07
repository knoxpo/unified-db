// Native protocol client: mutual TLS, 4-byte big-endian length, JSON body, version 3.
// See specs/wire-protocol.md. The Rust code is authoritative.
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import * as tls from "node:tls";

const VERSION = 6;
const MAX_FRAME = 16 * 1024 * 1024;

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
  throw new Error("unified-db-client needs JSON.rawJSON and JSON.parse source access (Node 22+, Bun 1.2+)");
}

/** JSON text to values. An integer too large for a number becomes a bigint. */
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

/** The client configuration `unified-db` writes as `client.json`. */
export interface ClientConfig {
  /** `host:port`. */
  address: string;
  server_name: string;
  ca_cert: string;
  client_cert: string;
  client_key: string;
  timeout_ms?: number;
}

/** Anything that can run one wire operation and return its output. */
export interface Executor {
  execute(transaction: unknown, operation: unknown, requestId?: string): Promise<any>;
}

export function requestId(): string {
  return randomUUID();
}

/** Resends after the first transport failure, pausing 50 ms and then 200 ms. */
const RETRY_PAUSES_MS = [50, 200];
/** Not deduplicated by request ID on the server, so never resent. */
const NEVER_RESENT = new Set([
  "Checkpoint", "Backup", "RotateKey", "CopyBegin", "CopyNext", "CopyCancel", "DatabaseCreate", "ApplyDatabaseChange",
]);
const variant = (operation: unknown): string =>
  typeof operation === "string" ? operation : Object.keys((operation as object) ?? {})[0] ?? "";

/**
 * One connection. It carries one request at a time; calls queue behind each other.
 *
 * A request outside a transaction that loses its connection is resent under the same request ID
 * on a new connection; the server applies a write at most once per ID. A lost `Commit` is
 * reconciled with one `Outcome` lookup. Nothing is resent while a transaction or copy job is
 * open, because those end with the connection.
 */
export class Client implements Executor {
  private buffer: Buffer = Buffer.alloc(0);
  /** Transactions and copy jobs owned by the current connection. */
  private readonly handles = new Set<string>();
  /** Context selected on this connection, restored after a reconnect. */
  private database: string | null = null;
  private namespace: string | null = null;
  private pending: { resolve(frame: Buffer): void; reject(error: Error): void } | null = null;
  private failure: Error | null = null;
  private queue: Promise<unknown> = Promise.resolve();
  private socket!: tls.TLSSocket;
  private readonly timeout: number;
  private readonly options: ClientConfig;

  private constructor(socket: tls.TLSSocket, options: ClientConfig) {
    this.options = options;
    this.timeout = options.timeout_ms ?? 30_000;
    this.attach(socket);
  }

  /** Events of a replaced socket are ignored, so they cannot fail its successor. */
  private attach(socket: tls.TLSSocket): void {
    this.socket = socket;
    this.buffer = Buffer.alloc(0);
    this.failure = null;
    socket.on("data", (chunk: Buffer) => {
      if (socket !== this.socket) return;
      this.buffer = Buffer.concat([this.buffer, chunk]);
      this.pump();
    });
    socket.on("error", (error) => socket === this.socket && this.fail(error));
    socket.on("close", () => socket === this.socket && this.fail(new Error("connection closed")));
  }

  /** Connects with a configuration object or the path of a `client.json`. */
  static async connect(config: ClientConfig | string): Promise<Client> {
    const options: ClientConfig =
      typeof config === "string" ? JSON.parse(readFileSync(config, "utf8")) : config;
    return new Client(await Client.dial(options), options);
  }

  private static dial(options: ClientConfig): Promise<tls.TLSSocket> {
    const timeout = options.timeout_ms ?? 30_000;
    const at = options.address.lastIndexOf(":");
    const port = Number(options.address.slice(at + 1));
    if (at < 1 || !Number.isInteger(port) || !(timeout >= 1 && timeout <= 600_000)) {
      throw new UnifiedDbError("Configuration", "address must be host:port and timeout_ms 1 to 600000");
    }
    return new Promise((resolve, reject) => {
      const socket = tls.connect({
        host: options.address.slice(0, at).replace(/^\[|\]$/g, ""),
        port,
        servername: options.server_name,
        ca: readFileSync(options.ca_cert),
        cert: readFileSync(options.client_cert),
        key: readFileSync(options.client_key),
        minVersion: "TLSv1.2",
        timeout,
      });
      const refuse = (error: Error) => {
        socket.destroy();
        reject(new UnifiedDbError("Transport", `connection unavailable: ${error.message}`));
      };
      socket.once("error", refuse);
      socket.once("timeout", () => refuse(new Error("timed out")));
      socket.once("secureConnect", () => {
        socket.removeAllListeners();
        socket.setTimeout(0);
        socket.setNoDelay(true);
        resolve(socket);
      });
    });
  }

  private fail(error: Error): void {
    this.failure ??= error;
    this.socket.destroy();
    this.pending?.reject(error);
    this.pending = null;
  }
  private pump(): void {
    if (!this.pending || this.buffer.length < 4) return;
    const length = this.buffer.readUInt32BE(0);
    if (length === 0 || length > MAX_FRAME) return this.fail(new Error("invalid frame length"));
    if (this.buffer.length < 4 + length) return;
    const frame = this.buffer.subarray(4, 4 + length);
    this.buffer = this.buffer.subarray(4 + length);
    this.pending.resolve(frame);
    this.pending = null;
  }
  private exchange(body: Buffer): Promise<Buffer> {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => this.fail(new Error("timed out")), this.timeout);
      this.pending = {
        resolve: (frame) => (clearTimeout(timer), resolve(frame)),
        reject: (error) => (clearTimeout(timer), reject(error)),
      };
      const header = Buffer.alloc(4);
      header.writeUInt32BE(body.length);
      this.socket.write(Buffer.concat([header, body]));
      this.pump();
    });
  }

  /**
   * Runs one operation and returns its output, or throws the database's error. A `Transport`
   * error carries the request ID: the outcome is unknown, and the connection is unusable.
   */
  execute(transaction: unknown, operation: unknown, id: string = requestId()): Promise<any> {
    const run = this.queue.then(async () => {
      let lost: unknown;
      for (let busy = 0; ; busy += 1) {
        try {
          return await this.send(transaction, operation, id);
        } catch (error) {
          if (!(error instanceof UnifiedDbError)) throw error;
          // `Busy` means none of it ran, so any request may be sent again after the wait.
          if (error.code === "Busy" && busy < RETRY_PAUSES_MS.length) {
            await new Promise((resolve) => setTimeout(resolve, Math.min(error.retryAfterMs ?? 50, 1000)));
            continue;
          }
          if (error.code !== "Transport") throw error;
          lost = error;
          break;
        }
      }
      const idle = this.handles.size === 0;
      this.handles.clear();
      if (transaction != null) {
        // Only a commit can have taken effect. No receipt is not proof of rollback.
        if (operation === "Commit" && (await this.reconnect())) {
          const found = await this.send(null, { Outcome: { id } }, requestId()).catch(() => null);
          if (found?.Outcome) return { Receipt: found.Outcome };
        }
        throw lost;
      }
      if (!idle || NEVER_RESENT.has(variant(operation))) throw lost;
      for (const pause of RETRY_PAUSES_MS) {
        await new Promise((resolve) => setTimeout(resolve, pause));
        if (!(await this.reconnect())) continue;
        try {
          return await this.send(transaction, operation, id);
        } catch (error) {
          if (!(error instanceof UnifiedDbError) || error.code !== "Transport") throw error;
          lost = error;
        }
      }
      throw lost;
    });
    this.queue = run.catch(() => {});
    return run;
  }

  /** A new connection with the previous database and namespace selected again. */
  private async reconnect(): Promise<boolean> {
    const { database, namespace } = this;
    try {
      this.socket.destroy();
      this.attach(await Client.dial(this.options));
      if (database !== null) await this.send(null, { DatabaseSelect: { name: database } }, requestId());
      if (namespace !== null) await this.send(null, { NamespaceSelect: { name: namespace } }, requestId());
      return true;
    } catch (error) {
      // The saved context outlives a failed restore: a later attempt must select it again
      // rather than resend into the default database or namespace.
      this.database = database;
      this.namespace = namespace;
      this.fail(error as Error);
      return false;
    }
  }

  /** One attempt on the current connection. */
  private async send(transaction: unknown, operation: any, id: string): Promise<any> {
    if (this.failure) throw new UnifiedDbError("Protocol", "reconnect after a transport or framing failure");
    const body = Buffer.from(
      stringify({ version: VERSION, request_id: id, transaction: transaction ?? null, operation }),
    );
    if (body.length > MAX_FRAME) throw invalid("request exceeds the 16 MiB frame limit");
    let response: any;
    try {
      response = parse((await this.exchange(body)).toString("utf8"));
    } catch (error) {
      this.fail(error as Error);
      throw new UnifiedDbError("Transport", `request outcome unknown: ${(error as Error).message}`, id);
    }
    if (response?.version !== VERSION || response.request_id !== id) {
      this.fail(new Error("response mismatch"));
      throw new UnifiedDbError("Protocol", "response version or request ID mismatch");
    }
    const result = response.result;
    if (result && typeof result === "object" && "Ok" in result) {
      const output = result.Ok;
      const kind = variant(operation);
      const opened = output?.Transaction ?? output?.CopyStarted;
      if (opened !== undefined) this.handles.add(String(opened));
      else if ((kind === "Commit" || kind === "Rollback") && transaction != null) this.handles.delete(String(transaction));
      else if (kind === "CopyCancel" || (kind === "CopyNext" && output?.CopyProgress?.complete)) {
        this.handles.delete(String(operation[kind].job));
      } else if (kind === "DatabaseSelect") {
        this.database = operation.DatabaseSelect.name;
        this.namespace = null;
      } else if (kind === "NamespaceSelect") this.namespace = operation.NamespaceSelect.name;
      return output;
    }
    const error = result?.Err;
    if (typeof error === "string") throw new UnifiedDbError(error);
    const [code, message] = Object.entries(error ?? { Protocol: "malformed response" })[0];
    if (code === "Busy") {
      const wait = Number((message as any)?.retry_after_ms ?? 0);
      throw Object.assign(new UnifiedDbError("Busy", `retry after ${wait} ms`), { retryAfterMs: wait });
    }
    throw new UnifiedDbError(code, String(message));
  }

  /** The stored receipt of a request, or null. Use after `CommitUnknown` or `Transport`. */
  async outcome(id: string): Promise<unknown> {
    return (await this.execute(null, { Outcome: { id } })).Outcome ?? null;
  }

  close(): void {
    this.failure ??= new Error("closed");
    this.socket.destroy();
  }
}
