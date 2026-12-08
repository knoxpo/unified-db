// Native protocol client: mutual TLS, 4-byte big-endian length, JSON body, version 3.
// See specs/wire-protocol.md. The Rust code is authoritative.
import { requestId, UnifiedDbError, parse, stringify } from "./values.ts";
import type { Executor } from "./values.ts";
import { Orm } from "./orm.ts";
import type { Schema } from "./orm.ts";
import { readFileSync } from "node:fs";
import * as tls from "node:tls";

const VERSION = 6;
const MAX_FRAME = 16 * 1024 * 1024;
const invalid = (message: string) => new UnifiedDbError("Invalid", message);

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

/** An ORM over the native unified-db engine: `new UnifiedDb(await connect(config, SCHEMA))`. */
export async function connect(config: ClientConfig | string, schema: Schema | string): Promise<Orm> {
  return new Orm(await Client.connect(config), schema);
}
