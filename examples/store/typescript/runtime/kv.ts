// udb:owned 007599925a007914 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// Runtime for a `redis` datasource. Each row of a model is one hash at `table:key`; its
// unique values, indexes, defaults and relations are kept by the function library that
// `udb push` loads into the server. This file holds no storage logic: every call encodes
// its arguments, runs one `FCALL`, and decodes the reply. A field travels as its wire value
// in JSON text, the form every other backend is sent, so each schema type reads back exactly.
// Portable: no Node or Bun APIs.
import { UnifiedDbError, decode, encode, model, parse, stringify } from "./values.ts";
import type { Type, Value } from "./values.ts";

/** A connection to Redis, from ./adapters. */
export interface RedisAdapter {
  /** Runs one command, such as `["FCALL", name, "0", …]`, and resolves to its reply. */
  command(args: string[]): Promise<unknown>;
  /** Runs the commands as one MULTI/EXEC transaction and resolves to their replies. */
  multi(commands: string[][]): Promise<unknown[]>;
  close(): void;
}

interface ModelDef {
  name: string;
  table: string;
  primary_key: string[];
  /** `@@paging`: the ways a query on this model may be paged. */
  paging?: { cursor: boolean; offset: boolean; max: number };
  fields: { name: string; kind: { Scalar?: { ty: Type; nullable: boolean; default: unknown } } }[];
}
interface SchemaDef {
  datasource?: { name: string };
  enums: { name: string; values: string[] }[];
  models: ModelDef[];
}

const invalid = (message: string) => new UnifiedDbError("Invalid", message);

/** A generated client's `SCHEMA`, read once for all its stores. */
export function schema(text: string): SchemaDef {
  return model(text) as SchemaDef;
}

/** A row reply as a map: clients answer with a flat list, a Map or an object. */
function hash(reply: unknown): Map<string, string> {
  if (reply instanceof Map) return new Map([...reply].map(([k, v]) => [String(k), String(v)]));
  if (Array.isArray(reply)) {
    const out = new Map<string, string>();
    for (let i = 0; i + 1 < reply.length; i += 2) out.set(String(reply[i]), String(reply[i + 1]));
    return out;
  }
  return new Map(Object.entries((reply ?? {}) as Record<string, unknown>).map(([k, v]) => [k, String(v)]));
}

/** Sixteen random bytes in hex: what every `uuid()` default of one call is made from. */
function random(): string {
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * Runs one function of the library `udb_<datasource>`. The library says what went wrong as
 * `UDB:Code message`; a server it was never pushed to has no such function.
 */
export async function call(redis: RedisAdapter, lib: string, name: string, args: string[]): Promise<unknown> {
  try {
    return await redis.command(["FCALL", `${lib}_${name}`, "0", ...args]);
  } catch (error) {
    const text = error instanceof Error ? error.message : String(error);
    const ours = /UDB:(\w+) (.*?)(?: script: .*)?$/s.exec(text);
    if (ours) throw new UnifiedDbError(ours[1], ours[2]);
    if (/Function not found/i.test(text)) {
      throw new UnifiedDbError("Configuration", `the server has no function ${lib}_${name}: run \`udb push\``);
    }
    throw new UnifiedDbError("Transport", text);
  }
}

/** A routine of a redis datasource: its parameters by type, and its result's. */
export async function routine(
  db: { redis: RedisAdapter; lib: string },
  name: string,
  types: Type[],
  values: unknown[],
): Promise<unknown> {
  const args = types.map((ty, i) => stringify(encode(ty, values[i], `${name}: argument ${i + 1}`)));
  const reply = await call(db.redis, db.lib, `fn_${name}`, [random(), ...args]);
  return reply === null || reply === undefined ? null : decode(parse(String(reply)) as Value);
}

/**
 * A procedure whose loop has `chunk`: each call handles one chunk of rows and answers where
 * it stopped, and the call is repeated from there until the rows are done. Each call runs
 * alone on the server; the calls together do not, so another client's writes may fall
 * between two of them, and a failure leaves the chunks before it made.
 */
export async function chunked(
  db: { redis: RedisAdapter; lib: string },
  name: string,
  types: Type[],
  values: unknown[],
): Promise<void> {
  const args = types.map((ty, i) => stringify(encode(ty, values[i], `${name}: argument ${i + 1}`)));
  let cursor = "";
  do {
    const reply = await call(db.redis, db.lib, `fn_${name}`, [random(), ...args, cursor]);
    cursor = reply === null || reply === undefined ? "" : String(reply);
  } while (cursor !== "");
}

/** Conditions on one field of a query. */
export interface Ops<T> {
  equals?: T;
  not?: T;
  lt?: T;
  lte?: T;
  gt?: T;
  gte?: T;
}

const OPERATORS: Record<string, string> = { equals: "==", not: "!=", lt: "<", lte: "<=", gt: ">", gte: ">=" };

/**
 * The rows of one model. A query is answered by the key, a unique value or an index; the
 * server refuses one that none of them answers rather than walk every row.
 */
export class Store<Row, Create, Key, Where = never, Unique = never, Update = never> {
  private readonly redis: RedisAdapter;
  private readonly lib: string;
  private readonly def: ModelDef;
  private readonly fields: { name: string; ty: Type; nullable: boolean; filled: boolean; values?: string[] }[] = [];

  constructor(redis: RedisAdapter, schema: SchemaDef, model: string) {
    const def = schema.models.find((m) => m.name === model);
    if (!def) throw new UnifiedDbError("Configuration", `the schema has no model ${model}`);
    if (!schema.datasource) throw new UnifiedDbError("Configuration", "the schema names no datasource");
    this.redis = redis;
    this.lib = `udb_${schema.datasource.name}`;
    this.def = def;
    for (const field of def.fields) {
      const scalar = field.kind.Scalar;
      if (!scalar) continue; // A relation: the library keeps it; it holds no column.
      let base = scalar.ty;
      while (typeof base === "object" && "Array" in base) base = base.Array;
      const named = typeof base === "object" && "Enum" in base ? base.Enum : undefined;
      const values = schema.enums.find((e) => e.name === named)?.values;
      const filled = scalar.default !== null && scalar.default !== undefined;
      this.fields.push({ name: field.name, ty: scalar.ty, nullable: scalar.nullable, filled, values });
    }
  }

  private field(name: string) {
    const field = this.fields.find((f) => f.name === name);
    if (!field) throw invalid(`${this.def.name} has no field ${name}`);
    return field;
  }

  /** One value as the library reads it, refused here when the field could not hold it. */
  private value(name: string, given: unknown): string {
    const field = this.field(name);
    const what = `${this.def.name}.${name}`;
    const value = encode(field.ty, given, what);
    // The library checks an enum too; refusing here saves the round trip.
    if (field.values && value !== "Null") {
      const bad = [given].flat(Infinity).find((item) => !field.values!.includes(item as string));
      if (bad !== undefined) throw invalid(`${what}: ${String(bad)} is not one of ${field.values.join(", ")}`);
    }
    return stringify(value);
  }

  /** The key's values in the model's order: the key itself, or its fields by name. */
  private key(key: Key | Unique): string[] {
    const names = this.def.primary_key;
    const parts = names.length === 1 && (typeof key !== "object" || key === null || key instanceof Date)
      ? [key as unknown]
      : names.map((name) => (key as Record<string, unknown>)[name]);
    return parts.map((part, i) => {
      if (part === null || part === undefined) throw invalid(`${this.def.name}.${names[i]}: a key is not null`);
      return this.value(names[i], part);
    });
  }

  private run(name: string, shape: object, values: string[]): Promise<unknown> {
    return call(this.redis, this.lib, name, [this.def.name, JSON.stringify(shape), ...values]);
  }

  private row(reply: unknown): Row {
    const found = hash(reply);
    const row: Record<string, unknown> = {};
    for (const field of this.fields) {
      const text = found.get(field.name);
      row[field.name] = text === undefined ? null : decode(parse(text) as Value);
    }
    return row as Row;
  }

  /** The fields of a row to write and their values; a required one without a default must be there. */
  private given(row: object, whole: boolean): { f: string[]; values: string[] } {
    const given = row as Record<string, unknown>;
    const f = Object.keys(given).filter((name) => given[name] !== undefined);
    const values = f.map((name) => this.value(name, given[name]));
    if (whole) {
      for (const field of this.fields) {
        if (!field.nullable && !field.filled && (given[field.name] === null || given[field.name] === undefined)) {
          throw invalid(`${this.def.name}.${field.name} is required`);
        }
      }
    }
    return { f, values };
  }

  /** `{ field: value }` or `{ field: { gt: value } }` as the operators the library reads. */
  private where(where: object | undefined): { w: string[][]; values: string[] } {
    const w: string[][] = [];
    const values: string[] = [];
    for (const [name, given] of Object.entries(where ?? {})) {
      if (given === undefined) continue;
      const plain = typeof given === "object" && given !== null && !(given instanceof Date);
      const ops = plain && Object.keys(given).every((op) => Object.hasOwn(OPERATORS, op)) ? (given as Record<string, unknown>) : { equals: given };
      for (const [op, value] of Object.entries(ops)) {
        if (value === undefined) continue;
        w.push([name, OPERATORS[op]]);
        values.push(this.value(name, value));
      }
    }
    return { w, values };
  }

  /** The row with this key, or `null`. */
  async get(key: Key): Promise<Row | null> {
    const reply = await this.run("get", {}, this.key(key));
    return reply === null || reply === undefined ? null : this.row(reply);
  }

  /**
   * Writes the whole row, replacing any row with its key, and starts the model's `@@ttl`
   * anew. A field left out takes its default, or null. One call: a reader sees the old row
   * or the new one, with its unique values and index entries, never a mix.
   */
  async set(row: Create): Promise<void> {
    const { f, values } = this.given(row as object, true);
    await this.run("set", { f, rand: random() }, values);
  }

  /** Writes a new row and gives it back with its defaults filled in; `Conflict` when its key or a unique value is taken. */
  async create(row: Create): Promise<Row> {
    const { f, values } = this.given(row as object, true);
    return this.row(await this.run("create", { f, rand: random() }, values));
  }

  /** Changes the fields given of the row with this key and gives the row back; `null` when there is none. */
  async update(key: Key, changes: Update): Promise<Row | null> {
    const { f, values } = this.given(changes as object, false);
    const reply = await this.run("update", { f }, [...this.key(key), ...values]);
    return reply === null || reply === undefined ? null : this.row(reply);
  }

  /** The one row with this key or unique value, or `null`. */
  async findUnique(where: Unique): Promise<Row | null> {
    const { w, values } = this.where(where as object);
    const rows = (await this.run("find", { w, take: 1 }, values)) as unknown[];
    return rows.length === 0 ? null : this.row(rows[0]);
  }

  /**
   * The rows that pass every condition, in the order of the index that answers them
   * (`desc` for the other way), at most `take` of them. On a model with `@@paging(offset)`,
   * `skip` passes over that many rows first: they are read and thrown away each time, so
   * `skip + take` is at most the model's `max`.
   */
  async findMany(query: { where?: Where; take?: number; skip?: number; desc?: boolean } = {}): Promise<Row[]> {
    const { w, values } = this.where(query.where as object | undefined);
    this.whole(query.take);
    if (query.skip !== undefined) {
      const max = this.def.paging?.offset ? this.def.paging.max : undefined;
      if (max === undefined) throw invalid(`${this.def.name} has no @@paging(offset): it takes no skip`);
      if (!Number.isInteger(query.skip) || query.skip < 0 || query.take === undefined || query.skip + query.take > max) {
        throw invalid(`${this.def.name}: skip needs take, and skip + take is at most ${max}`);
      }
    }
    const shape = { w, take: query.take, skip: query.skip, desc: query.desc === true ? true : undefined };
    return ((await this.run("find", shape, values)) as unknown[]).map((row) => this.row(row));
  }

  private whole(take: number | undefined): void {
    if (take !== undefined && (!Number.isInteger(take) || take < 1)) throw invalid("take: a whole number, 1 or more");
  }

  /**
   * One page of the rows that pass every condition, on a model with `@@paging(cursor)`: at
   * most `take` rows in the index's order, and `next`, the cursor to pass as `after` for the
   * page behind it, or `null` at the end. A page reads its own rows only, however far in it
   * is. The cursor is the index entry the page stopped at (the last value and the row's
   * key), so rows written or removed between two pages neither repeat nor hide a row that
   * stayed. It belongs to this `where` and `desc`.
   */
  async findPage(query: { where?: Where; take: number; after?: string | null; desc?: boolean }): Promise<{ rows: Row[]; next: string | null }> {
    const { w, values } = this.where(query.where as object | undefined);
    if (!this.def.paging?.cursor) throw invalid(`${this.def.name} has no @@paging(cursor)`);
    if (query.take === undefined) throw invalid("take: a page needs it");
    this.whole(query.take);
    if (query.after !== undefined && query.after !== null && !/^([0-9a-f]{2})+$/.test(query.after)) {
      throw invalid(`${this.def.name}: the cursor is not one of this query`);
    }
    const shape = { w, take: query.take, page: true, desc: query.desc === true ? true : undefined };
    const reply = await this.run("find", shape, [...values, query.after ?? ""]);
    const [rows, next] = Array.isArray(reply) ? reply : [[], null];
    return { rows: (rows as unknown[]).map((row) => this.row(row)), next: next === null || next === undefined ? null : String(next) };
  }

  /** How many rows pass every condition. */
  async count(query: { where?: Where } = {}): Promise<number> {
    const { w, values } = this.where(query.where as object | undefined);
    return Number(await this.run("count", { w }, values));
  }

  /** Removes the row, and what its relations say goes with it; `false` when there was none. */
  async delete(key: Key): Promise<boolean> {
    return Number(await this.run("delete", {}, this.key(key))) === 1;
  }

  /** Seconds until the row is removed; `null` when it stays; `undefined` when there is no row. */
  async ttl(key: Key): Promise<number | null | undefined> {
    const seconds = Number(await this.run("ttl", {}, this.key(key)));
    return seconds === -2 ? undefined : seconds === -1 ? null : seconds;
  }

  /** Removes the row after `seconds`, or keeps it for good with `null`; `false` when there is no row. */
  async expire(key: Key, seconds: number | null): Promise<boolean> {
    if (seconds !== null && (!Number.isInteger(seconds) || seconds < 1)) {
      throw invalid("expire: whole seconds, 1 or more, or null to keep the row");
    }
    return Number(await this.run("expire", seconds === null ? {} : { seconds }, this.key(key))) === 1;
  }
}
