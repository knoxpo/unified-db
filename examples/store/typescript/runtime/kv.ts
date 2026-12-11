// udb:owned 47a350e9871d77b6 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// Key-value runtime for a `redis` datasource. Each row of a model is one hash at
// `table:key`, found by its primary key alone. A field is stored as its wire value in JSON
// text, the form every other backend is sent, so each schema type reads back exactly.
// Portable: no Node or Bun APIs.
import { UnifiedDbError, decode, encode, model, parse, stringify } from "./values.ts";
import type { Type, Value } from "./values.ts";

/** A connection to Redis, from ./adapters. */
export interface RedisAdapter {
  /** Runs one command, such as `["HGETALL", key]`, and resolves to its reply. */
  command(args: string[]): Promise<unknown>;
  /** Runs the commands as one MULTI/EXEC transaction and resolves to their replies. */
  multi(commands: string[][]): Promise<unknown[]>;
  close(): void;
}

interface ModelDef {
  name: string;
  table: string;
  primary_key: string[];
  /** `@@ttl(seconds)`: a row is removed that long after it was last written. */
  ttl?: number;
  fields: { name: string; kind: { Scalar?: { ty: Type; nullable: boolean } } }[];
}
interface SchemaDef {
  enums: { name: string; values: string[] }[];
  models: ModelDef[];
}

const invalid = (message: string) => new UnifiedDbError("Invalid", message);

/** A generated client's `SCHEMA`, read once for all its stores. */
export function schema(text: string): SchemaDef {
  return model(text) as SchemaDef;
}

/** A HGETALL reply as a map: clients answer with a flat list, a Map or an object. */
function hash(reply: unknown): Map<string, string> {
  if (reply instanceof Map) return new Map([...reply].map(([k, v]) => [String(k), String(v)]));
  if (Array.isArray(reply)) {
    const out = new Map<string, string>();
    for (let i = 0; i + 1 < reply.length; i += 2) out.set(String(reply[i]), String(reply[i + 1]));
    return out;
  }
  return new Map(Object.entries((reply ?? {}) as Record<string, unknown>).map(([k, v]) => [k, String(v)]));
}

/** The rows of one model. No call reads or writes more than one row. */
export class Store<Row, Create, Key> {
  private readonly redis: RedisAdapter;
  private readonly def: ModelDef;
  private readonly fields: { name: string; ty: Type; nullable: boolean; values?: string[] }[] = [];
  private readonly key: { name: string; ty: Type };

  constructor(redis: RedisAdapter, schema: SchemaDef, model: string) {
    const def = schema.models.find((m) => m.name === model);
    if (!def) throw new UnifiedDbError("Configuration", `the schema has no model ${model}`);
    this.redis = redis;
    this.def = def;
    for (const field of def.fields) {
      const scalar = field.kind.Scalar;
      if (!scalar) throw new UnifiedDbError("Configuration", `${model}.${field.name}: a redis model holds columns only`);
      let base = scalar.ty;
      while (typeof base === "object" && "Array" in base) base = base.Array;
      const named = typeof base === "object" && "Enum" in base ? base.Enum : undefined;
      const values = schema.enums.find((e) => e.name === named)?.values;
      this.fields.push({ name: field.name, ty: scalar.ty, nullable: scalar.nullable, values });
    }
    const key = this.fields.find((f) => f.name === def.primary_key[0]);
    if (!key || def.primary_key.length !== 1) {
      throw new UnifiedDbError("Configuration", `${model}: a redis model is found by a one-field primary key`);
    }
    this.key = key;
  }

  /** Where a row is stored: `table:key`. */
  private at(key: Key): string {
    const value = encode(this.key.ty, key, `${this.def.name}.${this.key.name}`);
    if (value === "Null") throw invalid(`${this.def.name}.${this.key.name}: a key is not null`);
    const plain = decode(value);
    const text = ["string", "bigint", "number", "boolean"].includes(typeof plain)
      ? String(plain)
      : stringify(Object.values(value)[0]);
    return `${this.def.table}:${text}`;
  }

  /** The row with this key, or `null`. */
  async get(key: Key): Promise<Row | null> {
    const found = hash(await this.redis.command(["HGETALL", this.at(key)]));
    if (found.size === 0) return null;
    const row: Record<string, unknown> = {};
    for (const field of this.fields) {
      const text = found.get(field.name);
      row[field.name] = text === undefined ? null : decode(parse(text) as Value);
    }
    return row as Row;
  }

  /**
   * Writes the whole row, replacing any row with its key, and starts the model's `@@ttl`
   * anew. One transaction: a reader sees the old row or the new one, never a mix.
   */
  async set(row: Create): Promise<void> {
    const given = row as Record<string, unknown>;
    const unknown = Object.keys(given).find((name) => !this.fields.some((f) => f.name === name));
    if (unknown !== undefined) throw invalid(`${this.def.name} has no field ${unknown}`);
    const at = this.at(given[this.key.name] as Key);
    const write = ["HSET", at];
    for (const field of this.fields) {
      const what = `${this.def.name}.${field.name}`;
      const value = encode(field.ty, given[field.name], what);
      if (value === "Null" && !field.nullable) throw invalid(`${what} is required`);
      // Nothing else checks an enum here: the database does on PostgreSQL.
      if (field.values && value !== "Null") {
        const items = [given[field.name]].flat(Infinity);
        const bad = items.find((item) => !field.values!.includes(item as string));
        if (bad !== undefined) throw invalid(`${what}: ${String(bad)} is not one of ${field.values.join(", ")}`);
      }
      write.push(field.name, stringify(value));
    }
    const commands = [["DEL", at], write];
    if (this.def.ttl !== undefined) commands.push(["EXPIRE", at, String(this.def.ttl)]);
    await this.redis.multi(commands);
  }

  /** Removes the row; `false` when there was none. */
  async delete(key: Key): Promise<boolean> {
    return Number(await this.redis.command(["DEL", this.at(key)])) === 1;
  }

  /** Seconds until the row is removed; `null` when it stays; `undefined` when there is no row. */
  async ttl(key: Key): Promise<number | null | undefined> {
    const seconds = Number(await this.redis.command(["TTL", this.at(key)]));
    return seconds === -2 ? undefined : seconds === -1 ? null : seconds;
  }

  /** Removes the row after `seconds`, or keeps it for good with `null`; `false` when there is no row. */
  async expire(key: Key, seconds: number | null): Promise<boolean> {
    if (seconds !== null && (!Number.isInteger(seconds) || seconds < 1)) {
      throw invalid("expire: whole seconds, 1 or more, or null to keep the row");
    }
    const at = this.at(key);
    if (seconds === null) {
      await this.redis.command(["PERSIST", at]);
      return Number(await this.redis.command(["EXISTS", at])) === 1;
    }
    return Number(await this.redis.command(["EXPIRE", at, String(seconds)])) === 1;
  }
}
