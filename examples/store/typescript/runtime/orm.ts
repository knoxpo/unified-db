// udb:owned 508a923c295c40dd — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// Object-relational runtime. Every statement goes to the server as parameterized SQL, so
// authorization, policies, constraints and index maintenance are the database's. Values
// only ever travel as parameters; names come only from the schema model.
import { UnifiedDbError, decode, encode, model, parse, requestId, stringify } from "./values.ts";
import type { Executor, Type, Value } from "./values.ts";
import type { RedisAdapter } from "./kv.ts";
export type { RedisAdapter } from "./kv.ts";

/** What an action returns: nothing, a value of a schema type, a row of a model or its rows. */
export type ActionResult = null | { value: Type } | { row: string } | { rows: string };
/**
 * What a server reports of its replication, and how that differs from the schema's
 * `cluster` block: the reading of `db.cluster.status()`, `udb stats --json` and
 * `udb cluster check`. No address, host or connection string is in it.
 */
export interface ClusterStatus {
  role: "primary" | "standby";
  /** The write position of a primary, the replay position of a standby. */
  position: string | null;
  /** Whether the role may read other sessions' statistics; without that no standby is reported as missing. */
  visible: boolean;
  synchronous_commit: string;
  synchronous_standby_names: string;
  standbys: {
    name: string;
    state: string;
    sync: string;
    lag_bytes: number | null;
    write_lag_seconds: number | null;
    flush_lag_seconds: number | null;
    replay_lag_seconds: number | null;
    /** From the schema: its slot, whether it is within its `lag`, whether clients may read from it. */
    slot: string | null;
    within_lag: boolean | null;
    routed: boolean;
    declared: boolean;
    connected: boolean;
  }[];
  slots: { name: string; kind: string; active: boolean; wal_status: string | null; retained_bytes: number | null; declared: boolean }[];
  /** The declared parameters, with what the server holds for each. */
  settings: { scope: string; name: string; set: string; held: string | null; same: boolean; known: boolean; pending_restart: boolean; context: string | null }[];
  publications: { name: string; tables: string[]; declared: boolean; managed: boolean }[];
  /** What this database receives by logical replication; `running` is false when its worker has stopped. */
  subscriptions: { name: string; publications: string[]; enabled: boolean; running: boolean; declared: boolean }[];
  /** On a standby: its receiver's state and slot, and seconds since the last commit it replayed. */
  receiver: { status: string | null; slot: string | null } | null;
  replay_age_seconds: number | null;
  /** Every difference between the schema's block and the server. */
  drift: { what: string; problem: string; kind: string }[];
}

export * from "./values.ts";

// ---- schema model (the JSON a generated client embeds as SCHEMA) ----

interface ScalarDef {
  column: string;
  ty: Type;
  nullable: boolean;
  default: "Uuid" | "Now" | { Literal: Value } | { Call: string } | { Sql: string } | { Sequence: { name: string | null; start: number; step: number } } | null;
}
interface RelationDef {
  model: string;
  arity: "One" | "Optional" | "Many";
  name: string | null;
  fields: string[];
  references: string[];
}
interface ModelDef {
  name: string;
  table: string;
  namespace: string;
  /** `MemoryOnly`: an unlogged table, which a standby does not have. */
  storage?: "Durable" | "MemoryOnly";
  fields: { name: string; kind: { Scalar?: ScalarDef; Relation?: RelationDef } }[];
  primary_key: string[];
  unique: string[][];
  indexes: { fields: string[]; unique: boolean }[];
  search: { name: string }[];
  edge: { from_name?: string; to_name?: string; from_model: string; to_model: string } | null;
  /** `@@tenant`: one table per tenant, named without a schema. */
  tenant?: boolean;
  /** `@@shard`: spread over Citus nodes by a key field, or copied to every node. */
  shard?: { Key: string } | "Reference";
  traversals?: { name: string; model: string; edge: string; end: string }[];
}
export interface Schema {
  enums: { name: string; values: string[] }[];
  /** Declared JSON types. Absent in schema models written before types existed. */
  types?: { name: string; fields: { name: string; ty: Type; nullable: boolean }[] }[];
  models: ModelDef[];
  /** Roles access rules grant to, for `as`. Absent when the schema declares none. */
  roles?: { name: string; parents?: string[] }[];
  /** Per-transaction values rules read as `auth.name`. */
  auth?: { name: string; ty: Type; nullable: boolean }[];
  /** `auth from Model`: the role and values are read from the row whose key a client passes. */
  identity?: { model: string; key: string; role?: string; values: [string, string][] };
  /** `rules` says who enforces access rules: the database (the default), the client, or both. */
  datasource?: {
    rules?: "database" | "client" | "both";
    /** The `cluster` block: standbys a client may read from have `routed`; `reader` is a read endpoint. */
    cluster?: { standbys?: { name: string; lag_ms?: number; routed?: boolean }[]; reader?: boolean };
  };
  /** Models another datasource publishes and this one subscribes to: read here, written there. */
  mirrors?: string[];
  /** With client-checked rules: per model, per role, the SQL conditions `as` applies. */
  client_rules?: Record<string, Record<string, ClientRules>>;
}
/** What a role may do to a model: SQL over the model's table, `null` for not at all. */
interface ClientRules {
  read: string | null;
  create: string | null;
  update: string | null;
  update_check: string | null;
  delete: string | null;
  deny_read?: string[];
  deny_update?: string[];
}

interface Info {
  def: ModelDef;
  scalars: Map<string, ScalarDef>;
  relations: Map<string, RelationDef>;
  /** Field name by column name. */
  fields: Map<string, string>;
}
/** How a relation field joins its model to the target. */
interface Link {
  target: Info;
  /** Fields on the model that declares the relation field. */
  local: string[];
  /** Matching fields on the target. */
  remote: string[];
  ownsKey: boolean;
  many: boolean;
  /** Whether the foreign key may be set to NULL. */
  nullable: boolean;
}

// ---- internal query description, in wire values ----

type Rec = Record<string, any>;
type Key = [string, Value][];
type Cond =
  | { and: Cond[] }
  | { or: Cond[] }
  | { not: Cond }
  | { field: string; op: string; value: Value }
  /** A member inside a declared JSON type; `cast` is how it is read before comparing. */
  | { field: string; path: string[]; cast: string; op: string; value: Value }
  | { field: string; values: Value[]; negated: boolean }
  /** An array operator on a list stored as a PostgreSQL array: `&&` for hasSome, `@>` otherwise. */
  | { field: string; list: "has" | "hasSome" | "hasEvery"; value: Value }
  | { field: string; empty: boolean }
  | { field: string; mode: string; text: string; insensitive: boolean }
  | { relation: string; quantifier: string; filter: Cond };
interface Query {
  filter?: Cond;
  order: [string, boolean][];
  take?: number;
  skip?: number;
  cursor?: Key;
  select?: string[];
  include: [string, Query][];
}
interface Nested {
  verb: "create" | "connect" | "disconnect" | "delete";
  writes: Write[];
  keys: Key[];
}
interface Write {
  values: Rec;
  nested: [string, Nested][];
}

/** The engine bounds an IN list at 1,024 values. */
const MAX_IN = 1000;
const MAX_RELATION_DEPTH = 8;
const SIGNS: Record<string, string> = { equals: "=", not: "<>", lt: "<", lte: "<=", gt: ">", gte: ">=" };
const PATTERNS = ["contains", "startsWith", "endsWith"];
const LIST_OPS = ["has", "hasSome", "hasEvery", "isEmpty"];
const QUANTIFIERS = ["some", "every", "none", "is", "isNot"];
const AGGREGATES = ["sum", "avg", "min", "max"] as const;

const invalid = (message: string) => new UnifiedDbError("Invalid", message);
const notFound = () => new UnifiedDbError("NotFound", "record not found");
/** Schema names are ASCII identifiers, so quoting only preserves case. */
const quote = (name: string) => `"${name}"`;
const eq = (field: string, value: Value): Cond => ({ field, op: "equals", value });
const keyFilter = (key: Key): Cond => ({ and: key.map(([field, value]) => eq(field, value)) });
const list = <T>(value: T | T[]): T[] => (Array.isArray(value) ? value : [value]);
const isPlain = (value: unknown): value is Rec =>
  typeof value === "object" && value !== null && Object.getPrototypeOf(value) === Object.prototype;
/** Rejects option names this runtime does not know, so a typo is an error, not a no-op. */
function options(args: unknown, allowed: string[], what: string): Rec {
  if (args === undefined) return {};
  if (!isPlain(args)) throw invalid(`${what}: expected an object`);
  for (const name of Object.keys(args)) {
    if (!allowed.includes(name)) throw invalid(`${what}: unknown option \`${name}\``);
  }
  return args;
}
/** Whether a `where` holds `field` to one value or a list of values in every row it matches. */
function pins(where: unknown, field: string): boolean {
  if (!isPlain(where)) return false;
  const value = where[field];
  if (value !== undefined && value !== null) {
    if (!isPlain(value)) return true;
    if ((value.equals !== undefined && value.equals !== null) || Array.isArray(value.in)) return true;
  }
  if (Array.isArray(where.AND) && where.AND.some((part) => pins(part, field))) return true;
  return Array.isArray(where.OR) && where.OR.length > 0 && where.OR.every((part) => pins(part, field));
}
/** A row count or offset that is safe to write into SQL text. */
function count(value: unknown, what: string): number | undefined {
  if (value === undefined) return undefined;
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw invalid(`${what}: expected a non-negative integer`);
  }
  return value;
}
function table(info: Info): string {
  const { namespace, table } = info.def;
  return namespace === "public" ? quote(table) : `${quote(namespace)}.${quote(table)}`;
}
function canonical(info: Info): string {
  const { namespace, table } = info.def;
  return namespace === "public" ? table : `${namespace}.${table}`;
}
function scalar(info: Info, field: string): ScalarDef {
  const found = info.scalars.get(field);
  if (!found) throw invalid(`\`${info.def.name}\` has no scalar field \`${field}\``);
  return found;
}
/** `alias."column"`, or the bare quoted column when there is no alias. */
function column(info: Info, alias: string, field: string): string {
  const name = quote(scalar(info, field).column);
  return alias ? `${alias}.${name}` : name;
}
function hasRelation(filter: Cond): boolean {
  if ("and" in filter) return filter.and.some(hasRelation);
  if ("or" in filter) return filter.or.some(hasRelation);
  if ("not" in filter) return hasRelation(filter.not);
  return "relation" in filter;
}
function primaryKey(info: Info, row: Rec): Key {
  return info.def.primary_key.map((field) => [field, row[field] ?? "Null"]);
}
function randomUuid(): Value {
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  return { Uuid: Array.from(bytes) };
}

const FIND = ["where", "orderBy", "take", "skip", "cursor", "select", "include"];
const SHAPE = ["select", "include"];

/**
 * The runtime behind generated clients, usable directly by model and field name.
 *
 * Operations on one instance run one at a time. Inside `transaction`, use the instance the
 * callback receives; the outer one waits for the transaction to end.
 */
/** A standby this client may read from. */
interface Standby {
  name: string;
  client: Executor;
  /** How far behind the primary a read from it may be, in milliseconds. */
  lagMs: number;
  /** Until when its last check holds; it is asked again after that. */
  freshUntil: number;
  /** The primary's position after this client's last write: nothing older is read from it. */
  mustSee?: string;
}
/** Why a read that could have gone to a standby went where it did, for `routed`. */
export type Route = { target: "primary" | "standby"; standby?: string; pinned?: "after-write" | "lag" | "standby-error" | "no-standbys" };

/** A standby's refusal that the primary would not make: it is behind, cancelled the query, or is gone. */
const RETRY_ON_PRIMARY = new Set(["Conflict", "Transport", "Busy", "Unavailable"]);

export class Orm {
  /** The primary. A read that goes to a standby runs with this set to the standby's connection. */
  client: Executor;
  private standbys: Standby[] = [];
  private turn = 0;
  /** A write committed on this client that no standby has been checked against yet. */
  private written = false;
  /** The primary's position, sampled at most once a second: what a standby is measured against. */
  private samples: { at: number; lsn: string }[] = [];
  /** Where the last read that could be routed went, and why; for tests and tracing. */
  routed: Route = { target: "primary", pinned: "no-standbys" };

  readonly schema: Schema;
  private readonly models = new Map<string, Info>();
  /** Fixed for the lifetime of an instance handed to a `transaction` callback. */
  private readonly scoped: boolean;
  /**
   * Refuse, rather than warn about, a query on a `@@shard(key:)` model that does not pin the
   * key: Citus sends such a query to every node.
   */
  strictShards = false;
  /** The shard key value set by `shard`; queries on key-sharded models are limited to it. */
  private shardValue: unknown = undefined;
  private warned = new Set<string>();
  /** Inside `as` with client-checked rules: the role whose rules every statement applies. */
  private checking: string | null = null;
  /** Inside `read`: this instance only reads, and refuses a write before anything is sent. */
  private readOnly = false;
  /** Inside `read`, when its transaction is on a standby. */
  private onStandby = false;
  /** The Redis connection the schema's actions write to after their transaction commits. */
  redis?: RedisAdapter;
  private tx: unknown;
  private queue: Promise<unknown> = Promise.resolve();

  /** `schema` is the schema model, as an object or as the JSON a generated client embeds. */
  constructor(client: Executor, schema: Schema | string, transaction: unknown = null) {
    this.client = client;
    this.schema = typeof schema === "string" ? model(schema) : schema;
    this.tx = transaction;
    this.scoped = transaction !== null;
    if (!Array.isArray(this.schema?.models)) throw invalid("not a schema model");
    for (const def of this.schema.models) {
      const info: Info = { def, scalars: new Map(), relations: new Map(), fields: new Map() };
      for (const field of def.fields) {
        if (field.name in Object.prototype) throw invalid(`a field cannot be named ${field.name}`);
        if (field.kind.Scalar) {
          info.scalars.set(field.name, field.kind.Scalar);
          info.fields.set(field.kind.Scalar.column, field.name);
        } else if (field.kind.Relation) {
          info.relations.set(field.name, field.kind.Relation);
        }
      }
      this.models.set(def.name, info);
    }
  }

  /**
   * Refuses a write to a mirror: it would not reach the datasource that publishes the
   * model, and a row written here can stop replication into the table.
   */
  private owned(model: string): void {
    if (this.schema.mirrors?.includes(model)) {
      throw invalid(`\`${model}\` is a mirror of another datasource: it is read here and written where it is published`);
    }
  }
  private info(name: string): Info {
    const found = this.models.get(name);
    if (!found) throw invalid(`unknown model \`${name}\``);
    return found;
  }
  private link(info: Info, relation: string): Link {
    const r = info.relations.get(relation);
    if (!r) throw invalid(`\`${info.def.name}\` has no relation \`${relation}\``);
    const target = this.info(r.model);
    if (r.fields.length > 0) {
      return {
        target,
        local: r.fields,
        remote: r.references,
        ownsKey: true,
        many: false,
        nullable: r.arity === "Optional",
      };
    }
    const owner = [...target.relations.values()].find(
      (o) => o.fields.length > 0 && o.model === info.def.name && o.name === r.name,
    );
    if (!owner) throw invalid(`relation \`${relation}\` has no owning side`);
    return {
      target,
      local: owner.references,
      remote: owner.fields,
      ownsKey: false,
      many: r.arity === "Many",
      nullable: owner.arity === "Optional",
    };
  }

  // ---- transactions ----

  /**
   * Gives this client standbys to read from: reads outside a transaction, and functions
   * proven read-only, go to one of them in turn; everything else stays on the primary.
   * `lagMs` bounds how far behind a standby may be when it is read from.
   */
  route(standbys: { name: string; client: Executor; lagMs: number }[]): void {
    this.standbys = standbys.map((s) => ({ ...s, freshUntil: 0 }));
    this.routed = { target: "primary", pinned: standbys.length === 0 ? "no-standbys" : undefined };
  }
  private async position(client: Executor, sql: string, params: Value[] = []): Promise<string> {
    const output = await client.execute(null, { Sql: { query: sql, params } });
    return String(decode(output?.Rows?.rows?.[0]?.[0] ?? "Null"));
  }
  /**
   * The standby the next read may use, or none: then it runs on the primary.
   *
   * A client never reads from a standby anything older than its own last committed write:
   * after a write the primary's position is taken, and a standby is used only once it has
   * replayed up to it. Otherwise a standby must have replayed the position the primary had
   * `lagMs` ago; that is asked at most once a second per standby, so a read may be up to
   * one second staler than the bound.
   */
  private async standby(): Promise<Standby | undefined> {
    if (this.standbys.length === 0) return undefined;
    const now = Date.now();
    if (this.written) {
      // What this client wrote: every standby must show it before it is read from again.
      const lsn = await this.position(this.client, "SELECT pg_current_wal_lsn()::text");
      this.samples.push({ at: now, lsn });
      for (const s of this.standbys) s.mustSee = lsn;
      this.written = false;
    }
    let pinned: Route["pinned"] = "lag";
    for (let i = 0; i < this.standbys.length; i++) {
      const s = this.standbys[(this.turn + i) % this.standbys.length];
      if (s.mustSee === undefined && s.freshUntil > now) {
        this.turn = (this.turn + i + 1) % this.standbys.length;
        return s;
      }
      try {
        let bound = s.mustSee;
        if (bound === undefined) {
          if ((this.samples.at(-1)?.at ?? 0) <= now - 1000) {
            this.samples.push({ at: now, lsn: await this.position(this.client, "SELECT pg_current_wal_lsn()::text") });
            // Keep what the longest bound needs, and one sample older than that.
            const oldest = now - Math.max(...this.standbys.map((each) => each.lagMs)) - 2000;
            while (this.samples.length > 1 && this.samples[1].at < oldest) this.samples.shift();
          }
          // The newest position at least `lagMs` old; before one exists, an older-than-needed
          // bound would be unsafe, so the oldest known position stands in: it is stricter.
          const old = this.samples.filter((sample) => sample.at <= now - s.lagMs).at(-1);
          bound = (old ?? this.samples[0]).lsn;
        }
        const reached = await this.position(s.client, "SELECT (pg_last_wal_replay_lsn() >= $1::pg_lsn)::text", [{ Text: bound }]);
        if (reached === "true") {
          s.mustSee = undefined;
          s.freshUntil = now + 1000;
          this.turn = (this.turn + i + 1) % this.standbys.length;
          return s;
        }
        if (s.mustSee !== undefined) pinned = "after-write";
      } catch {
        pinned = "standby-error";
      }
      s.freshUntil = 0;
    }
    this.routed = { target: "primary", pinned };
    return undefined;
  }

  private exclusive<T>(work: () => Promise<T>): Promise<T> {

    const run = this.queue.then(work);
    this.queue = run.catch(() => {});
    return run;
  }
  /** Runs `work` in the open transaction, or in one of its own that then commits or rolls back. */
  private async atomic<T>(commit: boolean, work: () => Promise<T>): Promise<T> {
    if (this.tx !== null) return work();
    const begun = await this.client.execute(null, "Begin");
    if (begun?.Transaction === undefined) throw invalid("unexpected response to begin");
    this.tx = begun.Transaction;
    try {
      const result = await work();
      if (commit) {
        await this.commit();
        this.written = this.standbys.length > 0;
      }
      return result;
    } finally {
      if (this.tx !== null) {
        // Best effort: the server discards the transaction with the connection anyway.
        await this.client.execute(this.tx, "Rollback").catch(() => {});
        this.tx = null;
      }
    }
  }
  private async commit(): Promise<void> {
    const id = requestId();
    const transaction = this.tx;
    this.tx = null;
    try {
      await this.client.execute(transaction, "Commit", id);
    } catch (error) {
      const code = (error as UnifiedDbError).code;
      if (code === "Transport" || code === "CommitUnknown") {
        throw new UnifiedDbError("CommitUnknown", `commit outcome unknown; reconcile request ${id}`, id);
      }
      throw error;
    }
  }
  /**
   * Runs `work` in one transaction: committed if it resolves, rolled back if it throws. Conflicts
   * are thrown, not retried. An unknown commit outcome is the error code `CommitUnknown` with the
   * request ID and is never retried.
   */
  transaction<T>(work: (tx: Orm) => Promise<T>): Promise<T> {
    if (this.scoped) return work(this);
    return this.exclusive(() => this.atomic(true, () => work(this.view(this.tx, this.shardValue))));
  }
  /**
   * Runs `work` in one transaction that only reads, against one snapshot. With standbys it
   * runs on one of them, chosen as a single read's is: never one that is behind this
   * client's own last write, nor behind its `lag`; with none usable, on the primary.
   *
   * `tx` refuses every write, procedure and action before anything is sent, and the
   * transaction is `READ ONLY`, so a raw statement or a function that writes is refused by
   * the server (SQLSTATE 25006): it fails, and writes nowhere. A `MemoryOnly` model is
   * refused while the transaction is on a standby, which does not have its table. A
   * standby that fails part-way is not retried on the primary: `work` would run twice.
   */
  read<T>(work: (tx: Orm) => Promise<T>): Promise<T> {
    const only = (tx: Orm, standby: boolean) => {
      tx.readOnly = true;
      tx.onStandby = standby;
      return tx;
    };
    // Inside a transaction: the same transaction, through an instance that only reads.
    if (this.scoped) return work(only(this.view(this.tx, this.shardValue), this.onStandby));
    return this.exclusive(async () => {
      const standby = await this.standby();
      const primary = this.client;
      if (standby) this.client = standby.client;
      try {
        return await this.atomic(false, async () => {
          await this.run("SET TRANSACTION READ ONLY", []);
          const result = await work(only(this.view(this.tx, this.shardValue), standby !== undefined));
          if (standby) this.routed = { target: "standby", standby: standby.name };
          return result;
        });
      } catch (error) {
        // Asked again before it is next used: it may be gone, or replaying.
        if (standby && RETRY_ON_PRIMARY.has((error as UnifiedDbError)?.code)) standby.freshUntil = 0;
        throw error;
      } finally {
        this.client = primary;
      }
    });
  }
  /** A new instance over the same connection that keeps this one's shard settings. */
  private view(transaction: unknown, shard: unknown): Orm {
    const orm = new Orm(this.client, this.schema, transaction);
    orm.strictShards = this.strictShards;
    orm.shardValue = shard;
    orm.warned = this.warned;
    orm.checking = this.checking;
    orm.redis = this.redis;
    orm.readOnly = this.readOnly;
    orm.onStandby = this.onStandby;
    return orm;
  }
  /**
   * The table a read names: the table itself, or inside client-checked `as`, the rows and
   * columns the role may read, as PostgreSQL's policies and column privileges would leave
   * them. A column the role may not read is absent, so a query naming it fails.
   */
  private from(info: Info, op: "read"): string {
    const rules = this.allowed(info, op);
    if (rules === null) return table(info);
    const hidden = new Set(rules.deny_read ?? []);
    const columns = [...info.scalars.values()].filter((s) => !hidden.has(s.column)).map((s) => quote(s.column));
    // The caller names it (`AS t0`); inside, columns are qualified by the table's own name.
    return `(SELECT ${columns.join(", ")} FROM ${table(info)} WHERE ${rules.read})`;
  }
  /**
   * Inside client-checked `as`, the role's rules for `info`, refused when they do not allow
   * `op`; `null` when the client checks nothing.
   */
  private allowed(info: Info, op: "read" | "create" | "update" | "delete"): ClientRules | null {
    if (this.checking === null) return null;
    const rules = this.schema.client_rules?.[info.def.name]?.[this.checking];
    if (!rules || rules[op] === null || rules[op] === undefined) {
      throw new UnifiedDbError("Validation", `permission denied: role \`${this.checking}\` may not ${op} \`${info.def.name}\``);
    }
    return rules;
  }
  /** Refuses what a client cannot check, inside client-checked `as`. */
  private unchecked(what: string): void {
    if (this.checking !== null) {
      throw new UnifiedDbError("Validation", `permission denied: ${what} is not checked by the client; run it outside \`as\``);
    }
  }
  /**
   * The same client limited to one shard key value: every read and write of a `@@shard(key:)`
   * model gets `key = value`, so Citus sends it to the one node that holds it. A create fills
   * the key; a key that names another value is refused. Reference and unsharded models are
   * unchanged. Inside a transaction, use the scoped client in place of `tx`.
   */
  shard(value: unknown): Orm {
    if (value === undefined || value === null) throw invalid("shard takes a key value");
    return this.view(this.tx, value);
  }
  private shardKey(info: Info): string | undefined {
    const shard = info.def.shard;
    return typeof shard === "object" ? shard.Key : undefined;
  }
  /** A top-level `where` limited to the scoped key, or checked for pinning it. */
  private scopeWhere(info: Info, where: unknown): unknown {
    const key = this.shardKey(info);
    if (key === undefined) return where;
    if (this.shardValue !== undefined) {
      const pin = { [key]: this.shardValue };
      return where === undefined ? pin : { AND: [where, pin] };
    }
    if (!pins(where, key)) {
      const message = `\`${info.def.name}\` is sharded by \`${key}\`: a query without \`${key}\` runs on every node; filter on it or use shard(value)`;
      if (this.strictShards) throw invalid(message);
      if (!this.warned.has(info.def.name)) {
        this.warned.add(info.def.name);
        console.warn(`unified-db: ${message}`);
      }
    }
    return where;
  }
  /** A unique key or create data with the scoped key filled in, or refused when it differs. */
  private scopeRecord(info: Info, record: unknown): unknown {
    const key = this.shardKey(info);
    if (key === undefined || this.shardValue === undefined || !isPlain(record)) return record;
    const ty = scalar(info, key).ty;
    const what = `${info.def.name}.${key}`;
    if (record[key] === undefined) return { ...record, [key]: this.shardValue };
    if (stringify(encode(ty, record[key], what)) !== stringify(encode(ty, this.shardValue, what))) {
      throw invalid(`${what}: this client is limited to shard key ${String(this.shardValue)}`);
    }
    return record;
  }
  /**
   * Runs `work` in one transaction as a role of the schema, with its `auth` values set for that
   * transaction only (an unset value is null). The database's rules for that role then decide
   * which rows `work` sees and changes. PostgreSQL only.
   *
   * With `auth { … }` the caller passes the role and the values. With `auth from Model { … }`
   * it passes only the key: the role and the values are read from that row, in the same
   * transaction and before the role takes effect. No row, or a role the schema does not
   * declare, is refused.
   *
   * With `{ read: true }` the transaction only reads, as `read` runs one: on a standby when
   * there is one to use, with every write refused. The row an `auth from Model` request
   * runs as is still read on the primary, first: on a standby a role just taken away would
   * go on applying for as long as the standby is behind.
   */
  as<T>(auth: { role?: string; [value: string]: unknown }, work: (tx: Orm) => Promise<T>, options: { read?: boolean } = {}): Promise<T> {
    if (this.scoped) throw invalid("call `as` on the client, not inside a transaction");
    const identity = this.schema.identity;
    const passable = identity
      ? [identity.key, ...(identity.role ? [] : ["role"])]
      : ["role", ...(this.schema.auth ?? []).map((a) => a.name)];
    for (const name of Object.keys(auth ?? {})) {
      if (passable.includes(name)) continue;
      throw invalid(
        identity
          ? `\`${name}\` is read from \`${identity.model}\`: pass ${passable.map((p) => `\`${p}\``).join(" and ")}`
          : `\`${name}\` is not a value of the schema's auth block`,
      );
    }
    if (identity && (auth[identity.key] === undefined || auth[identity.key] === null)) {
      throw invalid(`pass \`${identity.key}\`: the key of the \`${identity.model}\` a request runs as`);
    }
    const declared = (role: unknown) => (this.schema.roles ?? []).some((r) => r.name === role);
    // A role the caller passes is checked before any statement; one read from a row, once read.
    if (!identity?.role && !declared(auth.role)) throw invalid(`\`${auth.role}\` is not a role of the schema`);
    const enter = async (tx: Orm, known?: Rec | null) => {
      let role = auth.role;
      let values: [string, unknown][] = Object.entries(auth).filter(([name]) => name !== "role");
      if (identity) {
        // Read as the program's own login, before the role switch, so the row is not filtered.
        const field = identity.values.find(([name]) => name === identity.key)![1];
        const row = known !== undefined ? known : await tx.findUnique(identity.model, { where: { [field]: auth[identity.key] } });
        if (!row) throw invalid(`no \`${identity.model}\` has ${field} ${String(auth[identity.key])}`);
        if (identity.role) role = row[identity.role] ?? undefined;
        values = identity.values.map(([name, f]) => [name, row[f]]);
      }
      if (!declared(role)) throw invalid(`\`${role}\` is not a role of the schema`);
      const params: Value[] = [];
      for (const [name, value] of values) {
        if (value === undefined || value === null) continue;
        let text: string;
        if (typeof value === "string") text = value;
        else if (typeof value === "number" || typeof value === "bigint" || typeof value === "boolean") text = String(value);
        else if (value instanceof Date) text = value.toISOString();
        else throw invalid(`auth value \`${name}\` is a string, number, bigint, boolean or Date`);
        // Setting names are folded to lower case, as the schema's rules read them.
        params.push({ Text: `udb.${name.toLowerCase()}` }, { Text: text });
      }
      // `rules "client"` makes no database roles: the client alone applies the role's rules.
      const at = this.schema.datasource?.rules ?? "database";
      if (at !== "client") await tx.run(`SET LOCAL ROLE "${role!.replaceAll('"', '""')}"`, []);
      if (params.length > 0 && this.schema.models.some((m) => m.shard)) {
        // With tables spread over Citus nodes, a statement runs in the workers' own sessions,
        // which a set_config on this one does not reach: the rules would read no auth value
        // there and match nothing. Citus carries SET LOCAL to them while
        // citus.propagate_set_commands is 'local'. SET takes no arguments, so each value is
        // written as a string in which a quote and a backslash stand for themselves. The
        // role, set before, is not carried.
        await tx.run("SET LOCAL citus.propagate_set_commands TO 'local'", []);
        for (let i = 0; i < params.length; i += 2) {
          const [name, text] = [(params[i] as { Text: string }).Text, (params[i + 1] as { Text: string }).Text];
          if (!/^[a-z0-9_.]+$/.test(name) || text.includes("\0")) throw invalid(`\`${name}\` cannot name or hold an auth value`);
          await tx.run(`SET LOCAL ${name} = E'${text.replaceAll("\\", "\\\\").replaceAll("'", "''")}'`, []);
        }
        await tx.run("SET LOCAL citus.propagate_set_commands TO 'none'", []);
      } else if (params.length > 0) {
        // Every value in one statement: one round trip, however many there are.
        const calls = Array.from({ length: params.length / 2 }, (_, i) => `set_config($${2 * i + 1}, $${2 * i + 2}, true)`);
        await tx.run(`SELECT ${calls.join(", ")}`, params);
      }
      if (at !== "database") tx.checking = role!;
      return work(tx);
    };
    if (!options.read) return this.transaction((tx) => enter(tx));
    if (!identity) return this.read((tx) => enter(tx));
    const field = identity.values.find(([name]) => name === identity.key)![1];
    const row = this.exclusive(() =>
      this.atomic(false, () => this.view(this.tx, this.shardValue).findUnique(identity.model, { where: { [field]: auth[identity.key] } })),
    );
    return row.then((known) => {
      // No such row: refused here, before a standby is asked anything.
      if (!known) throw invalid(`no \`${identity.model}\` has ${field} ${String(auth[identity.key])}`);
      return this.read((tx) => enter(tx, known));
    });
  }
  private write<T>(work: () => Promise<T>): Promise<T> {
    if (this.readOnly) {
      return Promise.reject(invalid("this transaction only reads: a write, a procedure or an action is refused before anything is sent"));
    }
    return this.exclusive(() => this.atomic(true, work));
  }
  /**
   * Runs a read where it may be served: outside a transaction and `as`, with standbys, on
   * one of them, with every statement of the read on that one connection; otherwise on the
   * primary. A `MemoryOnly` model is read on the primary: a standby does not have its
   * table. A standby that fails the read (it cancelled the query to replay, or is gone) is
   * retried once on the primary, which is safe because nothing was written.
   */
  private reading<T>(model: string | undefined, work: () => Promise<T>): Promise<T> {
    return this.exclusive(async () => {
      const stored = model === undefined || this.models.get(model)?.def.storage !== "MemoryOnly";
      if (!stored && this.onStandby) {
        throw invalid(`\`${model}\` is MemoryOnly: a standby does not have its table, and this transaction is on one; read it outside \`read\``);
      }
      const standby = stored && this.tx === null && this.checking === null ? await this.standby() : undefined;
      if (!standby) return work();
      const primary = this.client;
      this.client = standby.client;
      try {
        const result = await work();
        this.routed = { target: "standby", standby: standby.name };
        return result;
      } catch (error) {
        if (!RETRY_ON_PRIMARY.has((error as UnifiedDbError)?.code)) throw error;
        standby.freshUntil = 0;
        this.client = primary;
        this.routed = { target: "primary", pinned: "standby-error" };
        return await work();
      } finally {
        this.client = primary;
      }
    });
  }
  /** Reads against one snapshot; the transaction is discarded. */
  private snapshot<T>(work: () => Promise<T>): Promise<T> {
    return this.reading(undefined, () => this.atomic(false, work));
  }

  private async run(query: string, params: Value[]): Promise<{ columns: string[]; rows: Value[][]; affected: number }> {
    const output = await this.client.execute(this.tx, { Sql: { query, params } });
    if (!output?.Rows) throw invalid("unexpected response to a statement");
    return { ...output.Rows, affected: Number(output.Rows.affected) };
  }
  /** Runs a query the model API cannot express. Parameters are wire values, `$1`, `$2`, …. */
  queryRaw(sql: string, params: Value[] = []): Promise<{ columns: string[]; rows: unknown[][] }> {
    this.unchecked("queryRaw");
    return this.exclusive(async () => {
      const { columns, rows } = await this.run(sql, params);
      return { columns, rows: rows.map((row) => row.map(decode)) };
    });
  }
  /** Runs the cluster status statement a generated client embeds and reads its one document. */
  async clusterStatus(sql: string): Promise<ClusterStatus> {
    const { rows } = await this.queryRaw(sql);
    const text = rows[0]?.[0];
    if (typeof text !== "string") throw new UnifiedDbError("Protocol", "the cluster status statement returned no document");
    return JSON.parse(text) as ClusterStatus;
  }
  /**
   * Runs a query that only reads, such as a function of the schema proven to write nothing:
   * like a model read, it may run on a standby.
   */
  readRaw(sql: string, params: Value[] = []): Promise<{ columns: string[]; rows: unknown[][] }> {
    this.unchecked("readRaw");
    return this.snapshot(async () => {
      const { columns, rows } = await this.run(sql, params);
      return { columns, rows: rows.map((row) => row.map(decode)) };
    });
  }
  /** Runs a data-changing statement in a transaction and returns the affected row count. */

  executeRaw(sql: string, params: Value[] = []): Promise<number> {
    this.unchecked("executeRaw");
    return this.write(async () => (await this.run(sql, params)).affected);
  }

  /**
   * Runs an action of the schema: its function `sql` in one transaction, which returns the
   * result. The redis writes it makes (`queues`) are rows of the outbox table, committed
   * with everything else; once the transaction has committed they are made by `drain`. They
   * are not part of the transaction: if one fails, PostgreSQL stays committed, the write
   * stays queued, and the error says so.
   */
  async action(name: string, sql: string, params: Value[], returns: ActionResult, queues = false): Promise<unknown> {
    this.unchecked(`action \`${name}\``);
    if (queues && this.scoped) {
      throw invalid(`action \`${name}\` writes redis after its transaction commits; call it outside a transaction`);
    }
    if (queues && !this.redis) {
      throw new UnifiedDbError("Configuration", `action \`${name}\` writes redis: pass \`redis\` to createClient`);
    }
    const reader = this.client.textReader?.bind(this.client);
    if (!reader) throw new UnifiedDbError("Configuration", "actions run on PostgreSQL");
    const bad = (what: string) => new UnifiedDbError("Protocol", `action \`${name}\` returned ${what}`);
    const row = (model: string, cells: unknown): unknown => {
      const scalars = [...this.info(model).scalars];
      if (!Array.isArray(cells) || cells.length !== scalars.length) throw bad(`a row that is not a ${model}`);
      return Object.fromEntries(scalars.map(([field, s], i) => [field, decode(reader(s.ty)(cells[i] as string | null))]));
    };
    const result = await this.write(async () => {
      const text = decode((await this.run(sql, params)).rows[0]?.[0] ?? "Null");
      if (typeof text !== "string") throw bad("no result");
      // Every leaf is a string or null, so plain JSON.parse reads it.
      const found = (JSON.parse(text) as { result?: unknown }).result ?? null;
      if (returns === null) return undefined;
      if ("value" in returns) return decode(reader(returns.value)(found as string | null));
      if ("row" in returns) return found === null ? null : row(returns.row, found);
      if (Array.isArray(found)) return found.map((cells) => row(returns.rows, cells));
      throw bad("no rows");
    });
    if (queues) {
      const { stuck } = await this.drain().catch((error) => ({ stuck: (error as Error)?.message ?? String(error) }));
      if (stuck !== undefined) {
        throw new UnifiedDbError(
          "Transport",
          `action \`${name}\`: postgres is committed and its redis writes are queued; not all could be made, and those wait for the next drain: ${stuck}`,
        );
      }
    }
    return result;
  }

  /**
   * Makes the redis writes that committed actions queued, in the order of their versions,
   * and removes each from the outbox once it is made. One drain runs at a time for a
   * database; another waits for it, up to five seconds, so the writes of an action are made
   * by the time its call returns, or the caller is told. A write that fails is recorded
   * with its error and stays queued; the drain goes on with the rest, since the order
   * between rows does not matter: making a write twice, or after a newer one of the same
   * row, changes nothing, the row's version decides. `stuck` is the first failure.
   */
  async drain(): Promise<{ made: number; failed: number; stuck?: string }> {
    if (this.scoped) throw invalid("call `drain` on the client, not inside a transaction");
    const redis = this.redis;
    if (!redis) throw new UnifiedDbError("Configuration", "draining writes redis: pass `redis` to createClient");
    const outbox = '"public"."_udb_outbox"';
    const text = (value: string): Value => ({ Text: value });
    let [made, failed] = [0, 0];
    let stuck: string | undefined;
    // Past the rows this drain has seen, so one that failed is not tried again in this call.
    let after: [bigint, string] = [-(2n ** 63n), ""];
    for (;;) {
      const seen = await this.write(async () => {
        await this.run("SET LOCAL lock_timeout = '5s'", []);
        await this.run("SELECT pg_advisory_xact_lock(hashtext('_udb_outbox'))", []);
        const rows = (
          await this.run(
            `SELECT "id"::text, "v"::text, "op"::text FROM ${outbox} WHERE ("v", "id"::text) > ($1, $2) ORDER BY "v", "id"::text LIMIT 100`,
            [{ Int: after[0] }, text(after[1])],
          )
        ).rows;
        for (const cells of rows) {
          const [id, v, op] = cells.map(decode) as string[];
          after = [BigInt(v), id];
          const write = JSON.parse(op) as { source: string; model: string; k?: string; f?: string[]; set?: string[]; del?: string[] };
          const shape = write.set ? { op: "set", v, f: write.f } : { op: "delete", v };
          try {
            await redis.command(["FCALL", `udb_${write.source}_apply`, "0", write.model, JSON.stringify(shape), ...(write.set ?? write.del ?? [])]);
          } catch (error) {
            const reason = (error as Error)?.message ?? String(error);
            await this.run(`UPDATE ${outbox} SET "attempts" = "attempts" + 1, "error" = $2 WHERE "id" = $1::uuid`, [text(id), text(reason)]);
            failed += 1;
            stuck ??= reason;
            continue;
          }
          // Made: it goes, and with it the older writes of the same redis row that are still
          // queued. The library would refuse them as older; left to wait, one could outlive
          // the version a delete leaves behind and bring the row back.
          await this.run(
            `DELETE FROM ${outbox} WHERE "id" = $1::uuid OR ("v" < $2 AND "op"->>'source' = $3 AND "op"->>'model' = $4 AND "op"->>'k' = $5)`,
            [text(id), { Int: BigInt(v) }, text(write.source), text(write.model), write.k === undefined ? "Null" : text(write.k)],
          );
          made += 1;
        }
        return rows.length;
      });
      if (seen < 100) return stuck === undefined ? { made, failed } : { made, failed, stuck };
    }
  }

  // ---- arguments to the internal description ----

  private key(info: Info, where: unknown, what = "where"): Key {
    if (!isPlain(where)) throw invalid(`\`${info.def.name}\`: ${what} names the fields of a unique key`);
    return Object.entries(where)
      .filter(([, value]) => value !== undefined)
      .map(([field, value]) => [field, encode(scalar(info, field).ty, value, `${info.def.name}.${field}`)]);
  }
  private filter(info: Info, where: unknown): Cond {
    if (!isPlain(where)) throw invalid(`\`${info.def.name}\`: a condition is an object`);
    const parts: Cond[] = [];
    for (const [name, value] of Object.entries(where)) {
      if (value === undefined) continue;
      if (name === "AND" || name === "OR") {
        if (!Array.isArray(value)) throw invalid(`${name} takes a list of conditions`);
        const all = value.map((part) => this.filter(info, part));
        parts.push(name === "AND" ? { and: all } : { or: all });
      } else if (name === "NOT") {
        parts.push({ not: this.filter(info, value) });
      } else if (info.relations.has(name)) {
        const target = this.info(info.relations.get(name)!.model);
        if (!isPlain(value)) throw invalid(`\`${name}\`: a relation condition is an object`);
        for (const [quantifier, inner] of Object.entries(value)) {
          if (!QUANTIFIERS.includes(quantifier)) throw invalid(`\`${name}\`: unknown relation condition \`${quantifier}\``);
          if (inner !== undefined) parts.push({ relation: name, quantifier, filter: this.filter(target, inner) });
        }
      } else {
        parts.push(...this.conditions(info, name, value));
      }
    }
    return parts.length === 1 ? parts[0] : { and: parts };
  }
  private conditions(info: Info, field: string, value: unknown): Cond[] {
    const type = scalar(info, field).ty;
    const what = `${info.def.name}.${field}`;
    // A plain object is always a set of operators; other values are an equality shorthand.
    if (!isPlain(value)) return [eq(field, encode(type, value, what))];
    const insensitive = value.mode === "insensitive";
    if (value.mode !== undefined && value.mode !== "default" && !insensitive) {
      throw invalid(`${what}: mode is "default" or "insensitive"`);
    }
    const parts: Cond[] = [];
    for (const [op, operand] of Object.entries(value)) {
      if (operand === undefined || op === "mode") continue;
      if (op === "member") {
        parts.push(...this.members(field, type, [], operand, what));
      } else if (Object.hasOwn(SIGNS, op)) {
        parts.push({ field, op, value: encode(type, operand, what) });
      } else if (op === "in" || op === "notIn") {
        if (!Array.isArray(operand)) throw invalid(`${what}: \`${op}\` takes a list`);
        parts.push({ field, values: operand.map((item) => encode(type, item, what)), negated: op === "notIn" });
      } else if (PATTERNS.includes(op)) {
        if (typeof operand !== "string") throw invalid(`${what}: \`${op}\` takes a string`);
        parts.push({ field, mode: op, text: operand, insensitive });
      } else if (LIST_OPS.includes(op)) {
        // Only a list PostgreSQL stores as an array of scalars: a list of a declared type is
        // one JSON value, and a list of lists compares its elements flattened.
        const element = typeof type === "object" && "Array" in type ? type.Array : undefined;
        if (element === undefined || typeof element === "object" && ("Array" in element || "Composite" in element)) {
          throw invalid(`${what}: \`${op}\` applies to a list of scalars`);
        }
        if (op === "isEmpty") {
          if (typeof operand !== "boolean") throw invalid(`${what}: \`isEmpty\` takes true or false`);
          parts.push({ field, empty: operand });
        } else if (op === "has") {
          if (operand === null) throw invalid(`${what}: \`has\` takes a value, not null`);
          parts.push({ field, list: op, value: encode(type, [operand], what) });
        } else {
          if (!Array.isArray(operand) || operand.includes(null)) throw invalid(`${what}: \`${op}\` takes a list of values`);
          parts.push({ field, list: op as "hasSome" | "hasEvery", value: encode(type, operand, what) });
        }
      } else {
        throw invalid(`${what}: unknown operator \`${op}\``);
      }
    }
    return parts;
  }
  /** Conditions on members of a declared type. Every name is checked against the schema,
   *  because the path is written into the statement. */
  private members(field: string, type: Type, path: string[], value: unknown, what: string): Cond[] {
    const name = typeof type === "object" && "Composite" in type ? type.Composite : undefined;
    const def = (this.schema.types ?? []).find((t) => t.name === name);
    if (!def || !isPlain(value)) throw invalid(`${what}: \`member\` takes members of a declared type`);
    const parts: Cond[] = [];
    for (const [member, operand] of Object.entries(value)) {
      if (operand === undefined) continue;
      const found = def.fields.find((f) => f.name === member);
      const at = `${what}.${member}`;
      if (!found) throw invalid(`${at}: no such member`);
      const inner = [...path, member];
      const ty = found.ty;
      if (typeof ty === "object" && "Composite" in ty) {
        parts.push(...this.members(field, ty, inner, operand, at));
        continue;
      }
      const cast =
        ty === "Bool" ? "BOOLEAN" : ty === "Int" ? "BIGINT" : ty === "Float" ? "DOUBLE PRECISION" : ty === "Text" || (typeof ty === "object" && "Enum" in ty) ? "TEXT" : undefined;
      if (!cast) throw invalid(`${at}: only Bool, Int, Float, Text and enum members can be filtered`);
      const ops = isPlain(operand) ? operand : { equals: operand };
      for (const [op, item] of Object.entries(ops)) {
        if (item === undefined) continue;
        if (!Object.hasOwn(SIGNS, op)) throw invalid(`${at}: unknown operator \`${op}\``);
        parts.push({ field, path: inner, cast, op, value: encode(ty, item, at) });
      }
    }
    return parts;
  }
  private query(info: Info, args: unknown, allowed: string[]): Query {
    const a = options(args, allowed, info.def.name);
    const order: [string, boolean][] = [];
    for (const part of a.orderBy === undefined ? [] : list(a.orderBy)) {
      for (const [field, direction] of Object.entries(options(part, [...info.scalars.keys()], "orderBy"))) {
        if (direction !== "asc" && direction !== "desc") throw invalid(`orderBy.${field}: "asc" or "desc"`);
        order.push([field, direction === "desc"]);
      }
    }
    const include: [string, Query][] = [];
    for (const [relation, sub] of Object.entries(options(a.include, [...info.relations.keys()], "include"))) {
      if (sub === undefined || sub === false) continue;
      const target = this.info(info.relations.get(relation)!.model);
      include.push([relation, this.query(target, sub === true ? undefined : sub, FIND.filter((o) => o !== "cursor"))]);
    }
    const select =
      a.select === undefined
        ? undefined
        : Object.entries(options(a.select, [...info.scalars.keys()], "select"))
            .filter(([, wanted]) => wanted)
            .map(([field]) => field);
    return {
      filter: a.where === undefined ? undefined : this.filter(info, a.where),
      order,
      take: count(a.take, "take"),
      skip: count(a.skip, "skip"),
      cursor: a.cursor === undefined ? undefined : this.key(info, a.cursor, "cursor"),
      select,
      include,
    };
  }
  private data(info: Info, data: unknown): Write {
    if (!isPlain(data)) throw invalid(`\`${info.def.name}\`: data is an object`);
    const write: Write = { values: {}, nested: [] };
    for (const [name, value] of Object.entries(data)) {
      if (value === undefined) continue;
      const relation = info.relations.get(name);
      if (!relation) {
        write.values[name] = encode(scalar(info, name).ty, value, `${info.def.name}.${name}`);
        continue;
      }
      const target = this.info(relation.model);
      for (const [verb, arg] of Object.entries(options(value, ["create", "connect", "disconnect", "delete"], name))) {
        if (arg === undefined || arg === false) continue;
        const nested: Nested = { verb: verb as Nested["verb"], writes: [], keys: [] };
        if (verb === "create") nested.writes = list(arg).map((item) => this.data(target, item));
        else if (arg !== true) nested.keys = list(arg).map((item) => this.key(target, item, `${name}.${verb}`));
        write.nested.push([name, nested]);
      }
    }
    return write;
  }
  /** A stored record as JavaScript values, relations included. */
  private out(info: Info, record: Rec): Rec {
    const result: Rec = {};
    for (const [name, node] of Object.entries(record)) {
      const relation = info.relations.get(name);
      if (!relation) {
        result[name] = decode(node);
        continue;
      }
      const target = this.info(relation.model);
      result[name] = Array.isArray(node) ? node.map((r) => this.out(target, r)) : node && this.out(target, node);
    }
    return result;
  }

  // ---- SQL ----

  private sql(info: Info, alias: string, filter: Cond, depth: number, params: Value[]): string {
    const bind = (value: Value) => `$${params.push(value)}`;
    if ("and" in filter || "or" in filter) {
      const parts = "and" in filter ? filter.and : filter.or;
      if (parts.length === 0) return "and" in filter ? "1 = 1" : "1 = 0";
      return `(${parts.map((part) => this.sql(info, alias, part, depth, params)).join("and" in filter ? " AND " : " OR ")})`;
    }
    if ("not" in filter) return `NOT (${this.sql(info, alias, filter.not, depth, params)})`;
    if ("relation" in filter) {
      if (depth >= MAX_RELATION_DEPTH) throw invalid("relation filters nest at most 8 deep");
      const link = this.link(info, filter.relation);
      const inner = `t${depth + 1}`;
      const conditions = link.local.map(
        (local, i) => `${column(link.target, inner, link.remote[i])} = ${column(info, alias, local)}`,
      );
      const condition = this.sql(link.target, inner, filter.filter, depth + 1, params);
      conditions.push(filter.quantifier === "every" ? `NOT (${condition})` : condition);
      const exists = filter.quantifier === "some" || filter.quantifier === "is";
      return `${exists ? "" : "NOT "}EXISTS (SELECT ${column(link.target, inner, link.target.def.primary_key[0])} FROM ${this.from(link.target, "read")} AS ${inner} WHERE ${conditions.join(" AND ")})`;
    }
    let name = column(info, alias, filter.field);
    if ("path" in filter) {
      // Read as the member's type: an Int member is 64-bit, a Float member double precision.
      const json = `'$.${filter.path.join(".")}'`;
      name = `JSON_VALUE(${name}, ${json} RETURNING ${filter.cast})`;
    }
    // The array operators a GIN index on the column serves; a NULL list matches none.
    if ("list" in filter) return `${name} ${filter.list === "hasSome" ? "&&" : "@>"} ${bind(filter.value)}`;
    if ("empty" in filter) return `${name} ${filter.empty ? "=" : "<>"} '{}'`;
    if ("values" in filter) {
      if (filter.values.length > MAX_IN) throw invalid(`\`${filter.field}\`: an IN list holds at most ${MAX_IN} values`);
      if (filter.values.length === 0) return filter.negated ? "1 = 1" : "1 = 0";
      return `${name} ${filter.negated ? "NOT " : ""}IN (${filter.values.map(bind).join(", ")})`;
    }
    if ("text" in filter) {
      const escaped = filter.text.replace(/[!%_]/g, "!$&");
      const pattern =
        filter.mode === "contains" ? `%${escaped}%` : filter.mode === "startsWith" ? `${escaped}%` : `%${escaped}`;
      return `${name} ${filter.insensitive ? "ILIKE" : "LIKE"} ${bind({ Text: pattern })} ESCAPE '!'`;
    }
    if (filter.value === "Null") {
      if (filter.op === "equals") return `${name} IS NULL`;
      if (filter.op === "not") return `${name} IS NOT NULL`;
      throw invalid(`\`${filter.field}\`: only equality compares with NULL`);
    }
    return `${name} ${SIGNS[filter.op]} ${bind(filter.value)}`;
  }

  /** The ORDER BY terms of a query's order, the primary key breaking ties. */
  private ordering(info: Info, alias: string, order: [string, boolean][]): string {
    const all = [...order];
    for (const field of info.def.primary_key) {
      if (!all.some(([f]) => f === field)) all.push([field, false]);
    }
    return all.map(([f, d]) => `${column(info, alias, f)} ${d ? "DESC" : "ASC"}`).join(", ");
  }
  /**
   * `SELECT outputs FROM table AS t0` with the query's condition, cursor, order and slice. With
   * `bind`, the row count and offset are parameters too.
   */
  private statement(info: Info, query: Query, outputs: string[], params: Value[], bind: boolean): string {
    const key = info.def.primary_key;
    let text = `SELECT ${outputs.join(", ")} FROM ${this.from(info, "read")} AS t0`;
    let order = [...query.order];
    const conditions: string[] = [];
    if (query.filter) conditions.push(this.sql(info, "t0", query.filter, 0, params));
    if (query.cursor) {
      const cursor = query.cursor;
      const descending = order.length > 0 && order[0][1];
      if (order.length > key.length || order.some(([f, d], i) => f !== key[i] || d !== descending)) {
        throw invalid("a cursor needs ordering by the primary key in one direction");
      }
      if (cursor.length !== key.length || cursor.some(([f], i) => f !== key[i])) {
        throw invalid("a cursor lists the primary key fields in order");
      }
      order = key.map((f) => [f, descending]);
      // Lexicographic "at or after": (a > x) OR (a = x AND b > y) OR … OR (all equal).
      const [strict, last] = descending ? ["lt", "lte"] : ["gt", "gte"];
      const alternatives: Cond[] = cursor.map(([field, value], i) => ({
        and: [
          ...cursor.slice(0, i).map(([f, v]) => eq(f, v)),
          { field, op: i + 1 === cursor.length ? last : strict, value },
        ],
      }));
      conditions.push(this.sql(info, "t0", { or: alternatives }, 0, params));
    }
    if (conditions.length > 0) text += ` WHERE ${conditions.join(" AND ")}`;
    text += ` ORDER BY ${this.ordering(info, "t0", order)}`;
    const slice = (n: number) => (bind ? `$${params.push({ Int: BigInt(n) })}` : String(n));
    if (query.take !== undefined) text += ` LIMIT ${slice(query.take)}`;
    if (query.skip !== undefined) text += ` OFFSET ${slice(query.skip)}`;
    return text;
  }

  /** Whether `joined` can read an include tree: every level's row fits one json_build_array
   *  (100 arguments) and holds only types read back from their text form. */
  private joinable(info: Info, query: Query): boolean {
    return query.include.every(([relation, sub]) => {
      const target = this.link(info, relation).target;
      const fields = sub.select ?? [...target.scalars.keys()];
      const readable = (field: string) => {
        let ty = scalar(target, field).ty;
        while (typeof ty === "object" && "Array" in ty) ty = ty.Array;
        return ty !== "File" && !(typeof ty === "object" && "Unsupported" in ty);
      };
      return fields.length + sub.include.length <= 100 && fields.every(readable) && this.joinable(target, sub);
    });
  }
  /**
   * A read and its whole include tree as one statement (PostgreSQL). Each relation is a
   * correlated subquery that filters, orders and slices its rows inside the statement and
   * aggregates them to JSON; to-one relations are one JSON row or NULL. Nested columns travel in
   * their text form and `reader` turns them back into wire values by schema type, so they decode
   * exactly as the columns of a plain read do. Only selected columns leave the database.
   */
  private async joined(info: Info, query: Query, reader: (type: Type) => (text: string | null) => Value): Promise<Rec[]> {
    interface Level {
      info: Info;
      fields: string[];
      read: ((text: string | null) => Value)[];
      include: [string, boolean, Level][];
    }
    const params: Value[] = [];
    let aliases = 0;
    const nest = (parent: Info, at: string, relation: string, sub: Query): [string, boolean, Level] => {
      const link = this.link(parent, relation);
      const target = link.target;
      const alias = `j${++aliases}`;
      const fields = sub.select ?? [...target.scalars.keys()];
      const level: Level = { info: target, fields, read: fields.map((f) => reader(scalar(target, f).ty)), include: [] };
      const parts = level.fields.map((f) => `${column(target, alias, f)}::text`);
      for (const [name, inner] of sub.include) {
        const [text, many, child] = nest(target, alias, name, inner);
        parts.push(`(${text})`);
        level.include.push([name, many, child]);
      }
      const conditions = link.local.map((local, i) => `${column(target, alias, link.remote[i])} = ${column(parent, at, local)}`);
      if (sub.filter) conditions.push(this.sql(target, alias, sub.filter, 0, params));
      const row = `json_build_array(${parts.join(", ")})`;
      const from = `FROM ${this.from(target, "read")} AS ${alias} WHERE ${conditions.join(" AND ")}`;
      const order = this.ordering(target, alias, sub.order);
      const bind = (n: number) => `$${params.push({ Int: BigInt(n) })}`;
      // A to-one relation is its first row; take does not apply to it.
      const limit = !link.many ? " LIMIT 1" : sub.take === undefined ? "" : ` LIMIT ${bind(sub.take)}`;
      const offset = sub.skip ? ` OFFSET ${bind(sub.skip)}` : "";
      let text: string;
      if (!link.many) {
        text = `SELECT ${row} ${from} ORDER BY ${order}${limit}${offset}`;
      } else if (!limit && !offset) {
        text = `SELECT COALESCE(json_agg(${row} ORDER BY ${order}), '[]') ${from}`;
      } else {
        // The slice is taken in order, then aggregated in the same order.
        text =
          `SELECT COALESCE(json_agg(${alias}s.e ORDER BY ${alias}s.n), '[]') FROM (SELECT ${row} AS e, ` +
          `row_number() OVER (ORDER BY ${order}) AS n ${from} ORDER BY ${order}${limit}${offset}) AS ${alias}s`;
      }
      return [text, link.many, level];
    };
    const fields = query.select ?? [...info.scalars.keys()];
    const outputs = fields.map((f) => column(info, "t0", f));
    const include = query.include.map(([relation, sub], i) => {
      const [text, many, level] = nest(info, "t0", relation, sub);
      // As text: every leaf is a string or null, so plain JSON.parse reads it.
      outputs.push(`(${text})::text AS ${quote(`r${i}`)}`);
      return [relation, many, level] as const;
    });
    const decode = (level: Level, row: any[]): Rec => {
      const record: Rec = {};
      level.fields.forEach((f, i) => (record[f] = level.read[i](row[i])));
      level.include.forEach(([name, many, child], j) => (record[name] = relation(child, many, row[level.fields.length + j])));
      return record;
    };
    const relation = (level: Level, many: boolean, node: any): Rec[] | Rec | null =>
      many ? (node as any[][]).map((r) => decode(level, r)) : node === null ? null : decode(level, node);
    const { rows } = await this.run(this.statement(info, query, outputs, params, true), params);
    return rows.map((row) => {
      const record: Rec = Object.fromEntries(fields.map((f, i) => [f, row[i]]));
      include.forEach(([name, many, level], j) => {
        const cell = row[fields.length + j];
        record[name] = relation(level, many, cell === "Null" ? null : JSON.parse((cell as { Text: string }).Text));
      });
      return record;
    });
  }

  private async fetch(info: Info, query: Query, extra: string[] = []): Promise<Rec[]> {
    const links = query.include.map(([relation]) => this.link(info, relation));
    const fields = [...(query.select ?? info.scalars.keys())];
    for (const field of [...info.def.primary_key, ...extra, ...links.flatMap((l) => l.local)]) {
      if (!fields.includes(field)) fields.push(field);
    }
    const params: Value[] = [];
    const text = this.statement(info, query, fields.map((f) => column(info, "t0", f)), params, false);
    const { rows } = await this.run(text, params);
    const records: Rec[] = rows.map((row) => Object.fromEntries(fields.map((f, i) => [f, row[i]])));

    // Values have no total order in JavaScript; their encoding groups them.
    const group = (record: Rec, names: string[]) => names.map((f) => record[f] ?? "Null");
    for (const [i, [relation, sub]] of query.include.entries()) {
      const link = links[i];
      if (sub.cursor) throw invalid("a cursor is not available inside include");
      const keys = new Map<string, Value[]>();
      for (const record of records) {
        const values = group(record, link.local);
        if (!values.includes("Null")) keys.set(stringify(values), values);
      }
      // ponytail: related rows of all parents are read, then sliced per parent in memory.
      // Push take/skip into SQL with a window function if wide fan-out becomes a cost.
      const children = new Map<string, Rec[]>();
      const all = [...keys.values()];
      const size = link.remote.length === 1 ? MAX_IN : 32;
      for (let at = 0; at < all.length; at += size) {
        const chunk = all.slice(at, at + size);
        const byParent: Cond =
          link.remote.length === 1
            ? { field: link.remote[0], values: chunk.map((k) => k[0]), negated: false }
            : { or: chunk.map((k) => ({ and: link.remote.map((f, n) => eq(f, k[n])) })) };
        const filter = sub.filter ? { and: [sub.filter, byParent] } : byParent;
        for (const child of await this.fetch(link.target, { ...sub, filter, take: undefined, skip: undefined }, link.remote)) {
          const parent = stringify(group(child, link.remote));
          if (sub.select) {
            for (const name of link.remote) if (!sub.select.includes(name)) delete child[name];
          }
          children.set(parent, [...(children.get(parent) ?? []), child]);
        }
      }
      for (const record of records) {
        const related = (children.get(stringify(group(record, link.local))) ?? []).slice(sub.skip ?? 0);
        record[relation] = link.many ? related.slice(0, sub.take) : (related[0] ?? null);
      }
    }
    if (query.select) {
      for (const record of records) {
        for (const name of fields) {
          if (!query.select.includes(name) && !extra.includes(name)) delete record[name];
        }
      }
    }
    return records;
  }

  // ---- reads ----

  private many(info: Info, query: Query): Promise<Rec[]> {
    if (query.include.length === 0) return this.fetch(info, query);
    // One statement where the backend reads nested rows back by type (PostgreSQL); elsewhere
    // one statement per relation level, batched by parent keys, in one snapshot.
    const reader = this.client.textReader?.bind(this.client);
    if (reader && this.joinable(info, query)) return this.joined(info, query, reader);
    return this.atomic(false, () => this.fetch(info, query));
  }
  private async unique(info: Info, key: Key, shape: Query): Promise<Rec | null> {
    const fields = key.map(([field]) => field).sort();
    const same = (set: string[]) => stringify([...set].sort()) === stringify(fields);
    const { primary_key, unique, indexes } = info.def;
    if (!(same(primary_key) || unique.some(same) || indexes.some((i) => i.unique && same(i.fields)))) {
      throw invalid(`\`${info.def.name}\`: the key is not the primary key or a unique set`);
    }
    const found = await this.many(info, { ...shape, filter: keyFilter(key), order: [], take: undefined, skip: undefined, cursor: undefined });
    return found[0] ?? null;
  }
  private shape(info: Info, args: Rec): Query {
    return this.query(info, { select: args.select, include: args.include }, SHAPE);
  }
  private plain(): Query {
    return { order: [], include: [] };
  }

  /** Options: `where`, `orderBy`, `take`, `skip`, `cursor`, `select`, `include`. */
  findMany(model: string, args?: unknown): Promise<any[]> {
    return this.reading(model, async () => {
      const info = this.info(model);
      const a = options(args, FIND, model);
      const query = this.query(info, { ...a, where: this.scopeWhere(info, a.where) }, FIND);
      return (await this.many(info, query)).map((r) => this.out(info, r));
    });
  }
  async findFirst(model: string, args?: unknown): Promise<any | null> {
    return (await this.findMany(model, { ...options(args, FIND, model), take: 1 }))[0] ?? null;
  }
  /** `where` names the primary key or a declared unique set. */
  findUnique(model: string, args: unknown): Promise<any | null> {
    return this.reading(model, async () => {
      const info = this.info(model);
      const a = options(args, ["where", ...SHAPE], model);
      const found = await this.unique(info, this.key(info, this.scopeRecord(info, a.where)), this.shape(info, a));
      return found && this.out(info, found);
    });
  }
  count(model: string, args?: unknown): Promise<number> {
    return this.aggregate(model, { ...options(args, ["where"], model), count: true }).then((r) => r.count ?? 0);
  }
  /** One row of aggregates: `count: true`, and field lists for `sum`, `avg`, `min`, `max`. */
  async aggregate(model: string, args: unknown): Promise<AggregateResult> {
    const [first] = await this.groupBy(model, { ...options(args, ["where", "count", ...AGGREGATES], model), by: [] });
    return first ?? {};
  }
  /** Aggregates per distinct combination of the `by` fields, ordered by those fields. */
  groupBy(model: string, args: unknown): Promise<(AggregateResult & { by: Rec })[]> {
    return this.reading(model, async () => {
      const info = this.info(model);
      const a = options(args, ["by", "where", "having", "count", ...AGGREGATES], model);
      const by: string[] = a.by ?? [];
      const calls: [string, string | null][] = a.count ? [["count", null]] : [];
      for (const call of AGGREGATES) for (const field of a[call] ?? []) calls.push([call, field]);
      if (by.length + calls.length === 0) throw invalid("nothing to aggregate");
      const params: Value[] = [];
      const keys = by.map((f) => column(info, "t0", f));
      const outputs = [
        ...keys.map((k, i) => `${k} AS ${quote(`g${i}`)}`),
        ...calls.map(
          ([call, field], i) =>
            `${field === null ? "COUNT(*)" : `${call.toUpperCase()}(${column(info, "t0", field)})`} AS ${quote(`a${i}`)}`,
        ),
      ];
      let text = `SELECT ${outputs.join(", ")} FROM ${this.from(info, "read")} AS t0`;
      const where = this.scopeWhere(info, a.where);
      if (where !== undefined) text += ` WHERE ${this.sql(info, "t0", this.filter(info, where), 0, params)}`;
      if (keys.length > 0) text += ` GROUP BY ${keys.join(", ")}`;
      if (a.having !== undefined) text += ` HAVING ${this.having(info, a.having, params)}`;
      if (keys.length > 0) text += ` ORDER BY ${keys.join(", ")}`;
      const { rows } = await this.run(text, params);
      return rows.map((row) => {
        const result: Rec = { by: Object.fromEntries(by.map((f, i) => [f, decode(row[i])])) };
        calls.forEach(([call, field], i) => {
          let value = decode(row[by.length + i]);
          // PostgreSQL sums 64-bit integers as a numeric; the client returns an integer.
          if (call === "sum" && field !== null && scalar(info, field).ty === "Int" && typeof value === "object" && value !== null) {
            value = (value as { coefficient: bigint }).coefficient;
          }
          if (field === null) result.count = Number(value);
          else (result[call] ??= {})[field] = value;
        });
        return result as AggregateResult & { by: Rec };
      });
    });
  }

  /**
   * A `having` condition over aggregates, shaped as groupBy's results are: `count`, and
   * `sum`, `avg`, `min`, `max` by field, each a value or comparison operators, combined with
   * `AND`, `OR` and `NOT`. Values are parameters; `avg` compares as a Float (a Decimal's
   * as a Decimal), the others as the field's type.
   */
  private having(info: Info, having: unknown, params: Value[]): string {
    if (!isPlain(having)) throw invalid(`\`${info.def.name}\`: having is an object`);
    const parts: string[] = [];
    const compare = (expression: string, type: Type, ops: unknown, what: string) => {
      for (const [op, item] of Object.entries(isPlain(ops) ? ops : { equals: ops })) {
        if (item === undefined) continue;
        if (!Object.hasOwn(SIGNS, op)) throw invalid(`${what}: unknown operator \`${op}\``);
        if (item === null) {
          if (op !== "equals" && op !== "not") throw invalid(`${what}: only equality compares with NULL`);
          parts.push(`${expression} IS ${op === "not" ? "NOT " : ""}NULL`);
        } else {
          parts.push(`${expression} ${SIGNS[op]} $${params.push(encode(type, item, what))}`);
        }
      }
    };
    for (const [name, value] of Object.entries(having)) {
      if (value === undefined) continue;
      if (name === "AND" || name === "OR") {
        if (!Array.isArray(value)) throw invalid(`having.${name} takes a list of conditions`);
        const all = value.map((part) => this.having(info, part, params));
        parts.push(all.length === 0 ? (name === "AND" ? "1 = 1" : "1 = 0") : `(${all.join(` ${name} `)})`);
      } else if (name === "NOT") {
        parts.push(`NOT ${this.having(info, value, params)}`);
      } else if (name === "count") {
        compare("COUNT(*)", "Int", value, "having.count");
      } else if ((AGGREGATES as readonly string[]).includes(name)) {
        for (const [field, ops] of Object.entries(options(value, [...info.scalars.keys()], `having.${name}`))) {
          if (ops === undefined) continue;
          const ty = scalar(info, field).ty;
          const type: Type = name === "avg" && !(typeof ty === "object" && "Decimal" in ty) ? "Float" : ty;
          compare(`${name.toUpperCase()}(${column(info, "t0", field)})`, type, ops, `having.${name}.${field}`);
        }
      } else {
        throw invalid(`having: unknown aggregate \`${name}\``);
      }
    }
    return parts.length === 0 ? "1 = 1" : `(${parts.join(" AND ")})`;
  }

  // ---- writes ----

  /** `UPDATE … WHERE filter`; the filter may not use relations. */
  private async updateWhere(info: Info, filter: Cond, values: Rec): Promise<number> {
    const names = Object.keys(values);
    if (names.length === 0) return 0;
    const params: Value[] = [];
    const rules = this.allowed(info, "update");
    const denied = names.find((f) => rules?.deny_update?.includes(scalar(info, f).column));
    if (rules && denied) {
      throw new UnifiedDbError("Validation", `permission denied: role \`${this.checking}\` may not set \`${info.def.name}.${denied}\``);
    }
    const assignments = names.map((f) => `${column(info, "", f)} = $${params.push(values[f])}`);
    if (!rules) {
      const condition = this.sql(info, "", filter, 0, params);
      return (await this.run(`UPDATE ${table(info)} SET ${assignments.join(", ")} WHERE ${condition}`, params)).affected;
    }
    // Rows the role may read and update; each must still pass the rule after the change, and,
    // being returned, its read rule. A failing row aborts the statement in the database.
    const update = `UPDATE ${table(info)} SET ${assignments.join(", ")} WHERE (${rules.update}) AND ${this.checkedRows(info, filter, params)}`;
    const check = this.enforce(info, `(${rules.update_check}) AND (${rules.read})`);
    const { rows } = await this.run(this.checkedWrite(info, update, check), params);
    return rows.length;
  }
  /**
   * TRUE for a row that passes `check`; for one that does not, an error PostgreSQL raises
   * while running the statement, so the write never stands, even if the caller catches the
   * error and carries on. The failing branch reads a primary key column of the row
   * (`num_nulls` of it is 0), so the planner cannot work the cast out early and fail a
   * statement that changes no row when `check` is a constant.
   */
  private enforce(info: Info, check: string): string {
    const message = `new row violates the rules of role ${this.checking} for ${info.def.name}`.replaceAll("'", "''");
    const key = column(info, "", info.def.primary_key[0]);
    return `CASE WHEN COALESCE(${check}, FALSE) THEN TRUE ELSE ('${message}' || pg_catalog.repeat('', pg_catalog.num_nulls(${key})))::boolean END`;
  }
  /**
   * A write with its check as a term of a SELECT over the rows it returns, named as the
   * table, in the same statement, not of the write's own RETURNING: on a distributed table
   * Citus allows neither a subquery, which a rule's condition reads its auth values through,
   * nor anything volatile there.
   */
  private checkedWrite(info: Info, write: string, check: string, columns = ""): string {
    const base = quote(info.def.table);
    return `WITH ${base} AS (${write} RETURNING *) SELECT ${columns}${check} AS "__udb_allowed" FROM ${base}`;
  }
  private async deleteWhere(info: Info, filter: Cond): Promise<number> {
    const params: Value[] = [];
    const rules = this.allowed(info, "delete");
    if (!rules) {
      const condition = this.sql(info, "", filter, 0, params);
      return (await this.run(`DELETE FROM ${table(info)} WHERE ${condition}`, params)).affected;
    }
    const where = `(${rules.delete}) AND ${this.checkedRows(info, filter, params)}`;
    return (await this.run(`DELETE FROM ${table(info)} WHERE ${where}`, params)).affected;
  }
  /**
   * `(key) IN (…)`: the rows `filter` selects among those the role may read. The filter is
   * evaluated over the readable columns only, as PostgreSQL requires read access to every
   * column an update or delete names in its condition.
   */
  private checkedRows(info: Info, filter: Cond, params: Value[]): string {
    const key = info.def.primary_key.map((f) => column(info, "", f));
    const inner = info.def.primary_key.map((f) => column(info, "t0", f));
    const condition = this.sql(info, "t0", filter, 0, params);
    return `(${key.join(", ")}) IN (SELECT ${inner.join(", ")} FROM ${this.from(info, "read")} AS t0 WHERE ${condition})`;
  }
  /** The filter as ones without relations: itself, or the primary keys it selects. */
  private async plainFilters(info: Info, where: unknown): Promise<Cond[]> {
    if (where === undefined) return [{ and: [] }];
    const filter = this.filter(info, where);
    if (!hasRelation(filter)) return [filter];
    const keys = await this.fetch(info, { ...this.plain(), filter, select: info.def.primary_key });
    const filters: Cond[] = [];
    for (let at = 0; at < keys.length; at += 32) {
      filters.push({ or: keys.slice(at, at + 32).map((row) => keyFilter(primaryKey(info, row))) });
    }
    return filters;
  }
  /** Resolves the parent a to-one relation points at and copies its key into `values`. */
  private async pointAt(link: Link, nested: Nested, values: Rec): Promise<void> {
    let parent: Rec | null;
    if (nested.verb === "create" && nested.writes.length === 1) {
      parent = await this.createRow(link.target, nested.writes[0]);
    } else if (nested.verb === "connect" && nested.keys.length === 1) {
      parent = await this.unique(link.target, nested.keys[0], this.plain());
      if (!parent) throw notFound();
    } else if (nested.verb === "disconnect" && link.nullable) {
      for (const field of link.local) values[field] = "Null";
      return;
    } else {
      throw invalid("a to-one relation takes one create or connect, or a disconnect when optional");
    }
    link.local.forEach((local, i) => (values[local] = parent[link.remote[i]] ?? "Null"));
  }
  /** Applies a nested write to the records that point at `row`. */
  private async attach(row: Rec, link: Link, nested: Nested, creating: boolean): Promise<void> {
    const parent: Key = link.remote.map((remote, i) => [remote, row[link.local[i]] ?? "Null"]);
    const owned = (key: Key): Cond => ({ and: [keyFilter(key), keyFilter(parent)] });
    const exactlyOne = (affected: number) => {
      if (affected !== 1) throw notFound();
    };
    if (nested.verb === "create") {
      for (const write of nested.writes) {
        await this.createRow(link.target, { ...write, values: { ...write.values, ...Object.fromEntries(parent) } });
      }
    } else if (nested.verb === "connect") {
      for (const key of nested.keys) {
        exactlyOne(await this.updateWhere(link.target, keyFilter(key), Object.fromEntries(parent)));
      }
    } else if (nested.verb === "disconnect" && !creating && link.nullable) {
      const cleared = Object.fromEntries(link.remote.map((f) => [f, "Null"]));
      for (const key of nested.keys) exactlyOne(await this.updateWhere(link.target, owned(key), cleared));
    } else if (nested.verb === "delete" && !creating) {
      for (const key of nested.keys) exactlyOne(await this.deleteWhere(link.target, owned(key)));
    } else {
      throw invalid("this nested write does not apply here (disconnect needs an optional relation)");
    }
  }
  /** Splits a write's relations: to-one keys are resolved into `values`, the rest come later. */
  private async resolve(info: Info, write: Write, values: Rec): Promise<[Link, Nested][]> {
    const later: [Link, Nested][] = [];
    for (const [relation, nested] of write.nested) {
      const link = this.link(info, relation);
      if (link.ownsKey) await this.pointAt(link, nested, values);
      else later.push([link, nested]);
    }
    return later;
  }
  private async createRow(info: Info, write: Write): Promise<Rec> {
    const values: Rec = { ...write.values };
    const later = await this.resolve(info, write, values);
    for (const [field, def] of info.scalars) {
      if (Object.hasOwn(values, field)) continue;
      if (def.default === "Uuid") values[field] = randomUuid();
      else if (def.default === "Now") values[field] = { Timestamp: BigInt(Date.now()) * 1000n };
      else if (def.default && ("Call" in def.default || "Sql" in def.default || "Sequence" in def.default)) continue; // The database fills it.
      else if (def.default) values[field] = def.default.Literal;
      else if (def.nullable) values[field] = "Null";
      else throw invalid(`\`${info.def.name}.${field}\` is required`);
    }
    const params: Value[] = [];
    const names = Object.keys(values);
    const places = names.map((f) => `$${params.push(values[f])}`);
    // Inside client-checked `as`: the new row must pass the role's create rule, and, since it
    // is read back, its read rule over every column, as PostgreSQL requires of RETURNING.
    const rules = this.allowed(info, "create");
    if (rules && (rules.read === null || (rules.deny_read ?? []).length > 0)) {
      throw new UnifiedDbError("Validation", `permission denied: role \`${this.checking}\` may not read back a new \`${info.def.name}\``);
    }
    // A failing row aborts the statement in the database (see `enforce`).
    const insert = `INSERT INTO ${table(info)} (${names.map((f) => column(info, "", f)).join(", ")}) VALUES (${places.join(", ")})`;
    const { columns, rows } = await this.run(
      rules ? this.checkedWrite(info, insert, this.enforce(info, `(${rules.create}) AND (${rules.read})`), "*, ") : `${insert} RETURNING *`,
      params,
    );
    // The stored row is authoritative: triggers may have changed what was sent.
    columns.forEach((name, i) => {
      const field = info.fields.get(name);
      if (field !== undefined && rows[0]) values[field] = rows[0][i];
    });
    for (const [link, nested] of later) await this.attach(values, link, nested, true);
    return values;
  }
  private async updateRow(info: Info, key: Key, write: Write): Promise<Key> {
    const row = await this.unique(info, key, this.plain());
    if (!row) throw notFound();
    const values: Rec = { ...write.values };
    const later = await this.resolve(info, write, values);
    if (Object.keys(values).length > 0 && (await this.updateWhere(info, keyFilter(primaryKey(info, row)), values)) !== 1) {
      throw notFound();
    }
    Object.assign(row, values);
    for (const [link, nested] of later) await this.attach(row, link, nested, false);
    return primaryKey(info, row);
  }
  private async reload(info: Info, key: Key, shape: Query): Promise<Rec> {
    const found = await this.unique(info, key, shape);
    if (!found) throw notFound();
    return found;
  }

  /**
   * Creates a record and everything nested in `data`, atomically. Client-side `@default`
   * values fill fields the data leaves out.
   */
  create(model: string, args: unknown): Promise<any> {
    this.owned(model);
    return this.write(async () => {
      const info = this.info(model);
      const a = options(args, ["data", ...SHAPE], model);
      const row = await this.createRow(info, this.data(info, this.scopeRecord(info, a.data)));
      return this.out(info, await this.reload(info, primaryKey(info, row), this.shape(info, a)));
    });
  }
  /** Creates many records in one transaction and returns how many. */
  createMany(model: string, args: unknown): Promise<number> {
    this.owned(model);
    // ponytail: one INSERT per record; batch into multi-row VALUES when bulk load matters.
    return this.write(async () => {
      const info = this.info(model);
      const writes = list(options(args, ["data"], model).data).map((item) => this.data(info, this.scopeRecord(info, item)));
      for (const write of writes) await this.createRow(info, write);
      return writes.length;
    });
  }
  update(model: string, args: unknown): Promise<any> {
    this.owned(model);
    return this.write(async () => {
      const info = this.info(model);
      const a = options(args, ["where", "data", ...SHAPE], model);
      const key = await this.updateRow(info, this.key(info, this.scopeRecord(info, a.where)), this.data(info, a.data));
      return this.out(info, await this.reload(info, key, this.shape(info, a)));
    });
  }
  /** A lookup followed by a create or an update, in one transaction. */
  upsert(model: string, args: unknown): Promise<any> {
    this.owned(model);
    return this.write(async () => {
      const info = this.info(model);
      const a = options(args, ["where", "create", "update", ...SHAPE], model);
      const where = this.key(info, this.scopeRecord(info, a.where));
      const [create, update] = [this.data(info, this.scopeRecord(info, a.create)), this.data(info, a.update)];
      const key = (await this.unique(info, where, this.plain()))
        ? await this.updateRow(info, where, update)
        : primaryKey(info, await this.createRow(info, create));
      return this.out(info, await this.reload(info, key, this.shape(info, a)));
    });
  }
  /** Deletes one record and returns it as it was. */
  delete(model: string, args: unknown): Promise<any> {
    this.owned(model);
    return this.write(async () => {
      const info = this.info(model);
      const a = options(args, ["where", ...SHAPE], model);
      const where = this.key(info, this.scopeRecord(info, a.where));
      const record = await this.reload(info, where, this.shape(info, a));
      // A select may have dropped key fields from the record; the lookup key still works.
      const identity = primaryKey(info, record);
      const filter = keyFilter(identity.some(([, value]) => value === "Null") ? where : identity);
      if ((await this.deleteWhere(info, filter)) !== 1) throw notFound();
      return this.out(info, record);
    });
  }
  updateMany(model: string, args: unknown): Promise<number> {
    this.owned(model);
    return this.write(async () => {
      const info = this.info(model);
      const a = options(args, ["where", "data"], model);
      const write = this.data(info, a.data);
      if (write.nested.length > 0) throw invalid("updateMany changes scalar fields only");
      let affected = 0;
      for (const filter of await this.plainFilters(info, this.scopeWhere(info, a.where))) {
        affected += await this.updateWhere(info, filter, write.values);
      }
      return affected;
    });
  }
  deleteMany(model: string, args?: unknown): Promise<number> {
    this.owned(model);
    return this.write(async () => {
      const info = this.info(model);
      let affected = 0;
      for (const filter of await this.plainFilters(info, this.scopeWhere(info, options(args, ["where"], model).where))) {
        affected += await this.deleteWhere(info, filter);
      }
      return affected;
    });
  }

  // ---- native graph, text-search and JSON operations ----

  /** A record by field name from a stored row keyed by column name. Undeclared columns keep their name. */
  private stored(info: Info, row: Rec): Rec {
    return Object.fromEntries(Object.entries(row).map(([name, value]) => [info.fields.get(name) ?? name, decode(value)]));
  }
  /**
   * Records reachable from the record whose primary key is `start` over an edge model
   * within `hops` steps: records of the edge's `to` model, or of its `from` model when `inbound`.
   */
  traverse(edgeModel: string, start: unknown[], args: { hops: number; inbound?: boolean }): Promise<any[]> {
    this.unchecked("traverse");
    return this.reading(edgeModel, async () => {
      const info = this.info(edgeModel);
      const edge = info.def.edge;
      if (!edge) throw invalid(`\`${edgeModel}\` is not an edge model`);
      const inbound = args.inbound ?? false;
      // A second step would read one model's keys as the other's.
      if (edge.from_model !== edge.to_model && args.hops > 1) {
        throw invalid(`\`${edgeModel}\` joins two models, so it is walked one step: hops is 0 or 1`);
      }
      const [from, reached] = [this.info(inbound ? edge.to_model : edge.from_model), this.info(inbound ? edge.from_model : edge.to_model)];
      const key = from.def.primary_key;
      if (!Array.isArray(start) || start.length !== key.length) throw invalid("start lists the primary key values of a record");
      const operation = {
        Traverse: {
          table: canonical(info),
          start: start.map((value, i) => encode(scalar(from, key[i]).ty, value, "start")),
          hops: count(args.hops, "hops"),
          inbound,
        },
      };
      const output = await this.client.execute(this.tx, operation);
      if (!Array.isArray(output?.Records)) throw invalid("unexpected response to traverse");
      return output.Records.map((row: Rec) => this.stored(reached, row));
    });
  }
  /**
   * The records within `hops` steps of the `model` record whose primary key is `start`, over
   * its traversal field `field` (such as `following Customer[] @edge(Follows.followee)`).
   */
  /** The names of a model's traversal fields. */
  traversals(model: string): string[] {
    return (this.info(model).def.traversals ?? []).map((t) => t.name);
  }
  reach(model: string, field: string, start: unknown[], args: { hops: number }): Promise<any[]> {
    const t = this.info(model).def.traversals?.find((t) => t.name === field);
    if (!t) throw invalid(`\`${model}.${field}\` is not a traversal field`);
    const edge = this.info(t.edge).def.edge;
    if (!edge) throw invalid(`\`${t.edge}\` is not an edge model`);
    return this.traverse(t.edge, start, { hops: args.hops, inbound: t.end === edge.from_name });
  }
  /** Full-text matches of `text` in a `@@search` index, best first, with their scores. */
  search(model: string, index: string, text: string, limit: number): Promise<{ record: any; score: number }[]> {
    this.unchecked("search");
    return this.reading(model, async () => {
      const info = this.info(model);
      if (!info.def.search.some((s) => s.name === index)) throw invalid(`\`${model}\` has no search index \`${index}\``);
      // A client limited by `shard` searches that key's rows only, as its other reads do.
      const key = this.shardValue === undefined ? undefined : this.shardKey(info);
      const only = key === undefined ? undefined : { field: key, text: String(this.shardValue) };
      const operation = { Search: { table: canonical(info), index, query: text, limit: count(limit, "limit"), only } };
      const output = await this.client.execute(this.tx, operation);
      if (!Array.isArray(output?.Search)) throw invalid("unexpected response to search");
      return output.Search.map((hit: Rec) => ({ record: this.stored(info, hit.row), score: Number(hit.score) }));
    });
  }
  /**
   * The records whose `Vector` field is nearest to `vector`, nearest first, with the distance
   * under `metric` (`cosine` by default, `l2`, or `ip`: negative inner product). PostgreSQL only.
   */
  nearest(
    model: string,
    field: string,
    vector: number[],
    args: { limit: number; metric?: "cosine" | "l2" | "ip"; where?: unknown },
  ): Promise<{ record: any; distance: number }[]> {
    return this.reading(model, async () => {
      const info = this.info(model);
      const ty = scalar(info, field).ty;
      if (typeof ty !== "object" || !("Vector" in ty)) throw invalid(`\`${model}.${field}\` is not a Vector field`);
      const operator = { cosine: "<=>", l2: "<->", ip: "<#>" }[args.metric ?? "cosine"];
      const limit = count(args.limit, "limit");
      if (!operator || limit === undefined) throw invalid("nearest needs a limit and metric cosine, l2 or ip");
      const params: Value[] = [encode(ty, vector, `${model}.${field}`)];
      const at = column(info, "t0", field);
      let text = `SELECT (${at} ${operator} $1::vector) AS "__distance", t0.* FROM ${this.from(info, "read")} AS t0 WHERE ${at} IS NOT NULL`;
      // Limited to the shard key of a client `shard` gave, as its other reads are.
      const where = this.scopeWhere(info, args.where);
      if (where !== undefined) text += ` AND (${this.sql(info, "t0", this.filter(info, where), 0, params)})`;
      const { columns, rows } = await this.run(`${text} ORDER BY 1 LIMIT ${limit}`, params);
      return rows.map((row) => {
        const { __distance, ...stored } = Object.fromEntries(row.map((value, i) => [columns[i], value]));
        return { record: this.stored(info, stored), distance: Number(decode(__distance)) };
      });
    });
  }
  /**
   * Replaces the value at `path` inside a JSON field, or removes it when `replacement` is
   * undefined, leaving sibling paths (including ones this session may not read) untouched.
   */
  patchJson(model: string, where: unknown, field: string, path: string, replacement?: unknown): Promise<void> {
    this.owned(model);
    this.unchecked("patchJson");
    return this.write(async () => {
      const info = this.info(model);
      const row = await this.unique(info, this.key(info, where), this.plain());
      if (!row) throw notFound();
      const operation = {
        PatchJson: {
          table: canonical(info),
          key: primaryKey(info, row).map(([, value]) => value),
          field: scalar(info, field).column,
          path,
          replacement: replacement === undefined ? null : { Json: replacement },
        },
      };
      await this.client.execute(this.tx, operation);
    });
  }
}

// ---- types generated clients are written in ----

export interface AggregateResult {
  count?: number;
  sum?: Record<string, unknown>;
  avg?: Record<string, unknown>;
  min?: Record<string, unknown>;
  max?: Record<string, unknown>;
}
/** Comparison operators. `equals: null` and `not: null` test for NULL. */
export interface Ops<T> {
  equals?: T;
  not?: T;
  in?: NonNullable<T>[];
  notIn?: NonNullable<T>[];
  lt?: NonNullable<T>;
  lte?: NonNullable<T>;
  gt?: NonNullable<T>;
  gte?: NonNullable<T>;
}
/** A condition on one member of a declared JSON type. A missing member compares as null. */
export type MemberFilter<T> = T | null | { equals?: T | null; not?: T | null; lt?: T; lte?: T; gt?: T; gte?: T };
/** A value (equality) or operators. Object-shaped values always go through `equals`. */
export type Filter<T> = T | Ops<T>;
export interface TextOps<T> extends Ops<T> {
  contains?: string;
  startsWith?: string;
  endsWith?: string;
  mode?: "default" | "insensitive";
}
export type TextFilter<T> = T | TextOps<T>;
/** A list stored as a PostgreSQL array, `E` its element: the array operators a GIN index serves. */
export interface ListOps<E> extends Ops<E[] | null> {
  /** The list holds this value. */
  has?: E;
  /** The list holds at least one of these; none matches nothing. */
  hasSome?: E[];
  /** The list holds every one of these; none matches every list. */
  hasEvery?: E[];
  /** The list is empty (`true`) or not (`false`); a null list is neither. */
  isEmpty?: boolean;
}
export type ListFilter<E> = E[] | null | ListOps<E>;
export interface ManyFilter<W> {
  /** At least one related record matches. */
  some?: W;
  /** No related record fails the condition. */
  every?: W;
  /** No related record matches. */
  none?: W;
}
export interface OneFilter<W> {
  /** The related record exists and matches; `{}` matches any. */
  is?: W;
  /** There is no related record that matches. */
  isNot?: W;
}
/** The types of one model, bundled so a delegate needs a single type argument. */
export interface ModelTypes {
  model: unknown;
  where: unknown;
  unique: unknown;
  create: unknown;
  update: unknown;
  include: unknown;
  field: string;
  /** Traversal fields, by name, to the model each reaches. */
  reach: object;
}
export type OrderBy<F extends string> = { [K in F]?: "asc" | "desc" } | { [K in F]?: "asc" | "desc" }[];
export interface FindArgs<T extends ModelTypes> {
  where?: T["where"];
  /** The primary key breaks ties. */
  orderBy?: OrderBy<T["field"]>;
  take?: number;
  skip?: number;
  /** Primary-key values to start at, inclusive. Needs ordering by the primary key. */
  cursor?: T["unique"];
  include?: T["include"];
}
export type IncludeArgs<T extends ModelTypes> = Omit<FindArgs<T>, "cursor">;
export interface AggregateArgs<T extends ModelTypes> {
  where?: T["where"];
  count?: boolean;
  sum?: T["field"][];
  avg?: T["field"][];
  min?: T["field"][];
  max?: T["field"][];
}
/** A groupBy `having`: conditions over the aggregates of each group, shaped as its results. */
export interface Having<F extends string> {
  count?: Filter<number | bigint>;
  sum?: { [K in F]?: Filter<unknown> };
  avg?: { [K in F]?: Filter<unknown> };
  min?: { [K in F]?: Filter<unknown> };
  max?: { [K in F]?: Filter<unknown> };
  AND?: Having<F>[];
  OR?: Having<F>[];
  NOT?: Having<F>;
}

/** The typed operations of one model. Generated clients hold one per model. */
/** A mirrored model's delegate: what reads, and nothing that writes. */
export type Mirror<T extends ModelTypes> = Pick<
  Delegate<T>,
  "findMany" | "findFirst" | "findUnique" | "count" | "aggregate" | "groupBy"
>;

export class Delegate<T extends ModelTypes> {
  private readonly orm: Orm;
  private readonly model: string;
  /**
   * One function a traversal field: `reach.following(start, { hops })` gives the records
   * within `hops` steps (at most 8) of the record with primary key `start`.
   */
  readonly reach: { [K in keyof T["reach"]]: (start: unknown[], args: { hops: number }) => Promise<T["reach"][K][]> };
  constructor(orm: Orm, model: string) {
    this.orm = orm;
    this.model = model;
    this.reach = Object.fromEntries(
      orm.traversals(model).map((field) => [field, (start: unknown[], args: { hops: number }) => orm.reach(model, field, start, args)]),
    ) as Delegate<T>["reach"];
  }
  findMany(args?: FindArgs<T>): Promise<T["model"][]> {
    return this.orm.findMany(this.model, args);
  }
  findFirst(args?: FindArgs<T>): Promise<T["model"] | null> {
    return this.orm.findFirst(this.model, args);
  }
  findUnique(args: { where: T["unique"]; include?: T["include"] }): Promise<T["model"] | null> {
    return this.orm.findUnique(this.model, args);
  }
  create(args: { data: T["create"]; include?: T["include"] }): Promise<T["model"]> {
    return this.orm.create(this.model, args);
  }
  createMany(args: { data: T["create"][] }): Promise<number> {
    return this.orm.createMany(this.model, args);
  }
  update(args: { where: T["unique"]; data: T["update"]; include?: T["include"] }): Promise<T["model"]> {
    return this.orm.update(this.model, args);
  }
  upsert(args: { where: T["unique"]; create: T["create"]; update: T["update"]; include?: T["include"] }): Promise<T["model"]> {
    return this.orm.upsert(this.model, args);
  }
  delete(args: { where: T["unique"]; include?: T["include"] }): Promise<T["model"]> {
    return this.orm.delete(this.model, args);
  }
  /** Changes scalar fields of every matching record and returns how many. */
  updateMany(args: { where?: T["where"]; data: T["update"] }): Promise<number> {
    return this.orm.updateMany(this.model, args);
  }
  deleteMany(args?: { where?: T["where"] }): Promise<number> {
    return this.orm.deleteMany(this.model, args);
  }
  count(args?: { where?: T["where"] }): Promise<number> {
    return this.orm.count(this.model, args);
  }
  aggregate(args: AggregateArgs<T>): Promise<AggregateResult> {
    return this.orm.aggregate(this.model, args);
  }
  groupBy(args: AggregateArgs<T> & { by: T["field"][]; having?: Having<T["field"]> }): Promise<(AggregateResult & { by: Record<string, unknown> })[]> {
    return this.orm.groupBy(this.model, args);
  }
  /** Full-text matches in one of this model's `@@search` indexes, best first. */
  search(index: string, text: string, limit: number): Promise<{ record: T["model"]; score: number }[]> {
    return this.orm.search(this.model, index, text, limit);
  }
  /** The records whose `Vector` field is nearest to `vector`, nearest first. PostgreSQL only. */
  nearest(
    field: T["field"],
    vector: number[],
    args: { limit: number; metric?: "cosine" | "l2" | "ip"; where?: T["where"] },
  ): Promise<{ record: T["model"]; distance: number }[]> {
    return this.orm.nearest(this.model, field, vector, args);
  }
  /** Replaces or (without `replacement`) removes the value at `path` inside a JSON field. */
  patchJson(where: T["unique"], field: T["field"], path: string, replacement?: unknown): Promise<void> {
    return this.orm.patchJson(this.model, where, field, path, replacement);
  }
  /**
   * For an edge model: the records reachable from the record whose primary key is `start`.
   * `R` is the edge's `to` model, or its `from` model when `inbound`.
   */
  traverse<R = unknown>(start: unknown[], args: { hops: number; inbound?: boolean }): Promise<R[]> {
    return this.orm.traverse(this.model, start, args);
  }
}
