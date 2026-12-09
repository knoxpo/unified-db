// Customers, their orders and the orders' items, in tables named for one run, with the schema
// model `udb generate --emit-ir` would write for them. The include tests and the include
// benchmark share it.
import type { Schema } from "../runtime/orm.ts";
import type { Adapter, Result } from "../runtime/postgres.ts";

const scalar = (name: string, ty: unknown, nullable = false) => ({
  name,
  kind: { Scalar: { column: name, ty, nullable, default: null } },
});
const relation = (name: string, model: string, arity: string, fields: string[] = [], references: string[] = []) => ({
  name,
  kind: { Relation: { model, arity, name: null, fields, references } },
});
const model = (name: string, table: string, fields: unknown[], unique: string[][] = []) => ({
  name, table, namespace: "public", fields, primary_key: ["id"], unique, indexes: [], search: [], edge: null,
});

/** Table names for one run, so concurrent runs and other tests never share rows. */
export function names(suffix: string) {
  return { customer: `inc_customer_${suffix}`, order: `inc_order_${suffix}`, item: `inc_item_${suffix}`, card: `inc_card_${suffix}` };
}

export function schema(suffix: string, roles: string[] = []): Schema {
  const t = names(suffix);
  return {
    enums: [],
    models: [
      model("Customer", t.customer, [
        scalar("id", "Int"),
        scalar("name", "Text"),
        scalar("email", "Text", true),
        scalar("vip", "Bool"),
        scalar("joined", "Timestamp"),
        scalar("uid", "Uuid"),
        scalar("meta", "Json", true),
        scalar("tags", { Array: "Text" }),
        scalar("balance", { Decimal: null }),
        scalar("photo", "Bytes", true),
        scalar("born", "Date", true),
        relation("orders", "Order", "Many"),
        relation("card", "Card", "Optional"),
      ]),
      model("Order", t.order, [
        scalar("id", "Int"),
        scalar("customerId", "Int"),
        scalar("total", { Decimal: null }),
        scalar("placed", "Timestamp"),
        scalar("paid", "Bool"),
        relation("customer", "Customer", "One", ["customerId"], ["id"]),
        relation("items", "Item", "Many"),
      ]),
      model("Item", t.item, [
        scalar("id", "Int"),
        scalar("orderId", "Int"),
        scalar("sku", "Text"),
        scalar("qty", "Int"),
        scalar("flags", { Array: "Bool" }),
        scalar("weight", "Float", true),
        relation("order", "Order", "One", ["orderId"], ["id"]),
      ]),
      model("Card", t.card, [
        scalar("id", "Int"),
        scalar("customerId", "Int"),
        scalar("number", "Text"),
        relation("customer", "Customer", "One", ["customerId"], ["id"]),
      ], [["customerId"]]),
    ],
    roles: roles.map((name) => ({ name })),
    auth: roles.length > 0 ? [{ name: "customerId", ty: "Int", nullable: false }] : [],
  } as unknown as Schema;
}

export async function create(adapter: Adapter, suffix: string): Promise<void> {
  const t = names(suffix);
  for (const sql of [
    `CREATE TABLE "${t.customer}" (id bigint PRIMARY KEY, name text NOT NULL, email text, vip boolean NOT NULL,
      joined timestamptz NOT NULL, uid uuid NOT NULL, meta jsonb, tags text[] NOT NULL, balance numeric NOT NULL,
      photo bytea, born date)`,
    `CREATE TABLE "${t.order}" (id bigint PRIMARY KEY, "customerId" bigint NOT NULL REFERENCES "${t.customer}",
      total numeric NOT NULL, placed timestamptz NOT NULL, paid boolean NOT NULL)`,
    `CREATE INDEX ON "${t.order}" ("customerId")`,
    `CREATE TABLE "${t.item}" (id bigint PRIMARY KEY, "orderId" bigint NOT NULL REFERENCES "${t.order}",
      sku text NOT NULL, qty bigint NOT NULL, flags boolean[] NOT NULL, weight double precision)`,
    `CREATE INDEX ON "${t.item}" ("orderId")`,
    `CREATE TABLE "${t.card}" (id bigint PRIMARY KEY, "customerId" bigint NOT NULL UNIQUE REFERENCES "${t.customer}",
      number text NOT NULL)`,
  ]) {
    await adapter.query(sql, []);
  }
}

export async function drop(adapter: Adapter, suffix: string): Promise<void> {
  const t = names(suffix);
  await adapter.query(`DROP TABLE IF EXISTS "${t.card}", "${t.item}", "${t.order}", "${t.customer}"`, []);
}

/**
 * `customers` customers with `orders` orders each and `items` items per order, every value
 * derived from the ids. Customer 1 has a card; the last customer has no orders.
 */
export async function fill(adapter: Adapter, suffix: string, customers: number, orders: number, items: number): Promise<void> {
  const t = names(suffix);
  await adapter.query(
    `INSERT INTO "${t.customer}" SELECT c, 'customer ' || c, CASE WHEN c % 2 = 0 THEN NULL ELSE 'c' || c || '@x' END,
       c % 3 = 0, timestamptz '2024-01-01 00:00:00.123456+00' + c * interval '1 hour', md5(c::text)::uuid,
       CASE WHEN c % 2 = 0 THEN NULL ELSE jsonb_build_object('n', 9007199254740993, 'c', c) END, ARRAY['t' || c, 'a"b,{c}'],
       (c * 1000 + 1)::numeric / 100, CASE WHEN c % 2 = 0 THEN NULL ELSE '\\x00ff'::bytea END, date '2000-02-29' + c
     FROM generate_series(1, $1::int) c`,
    [String(customers)],
  );
  await adapter.query(
    `INSERT INTO "${t.order}" SELECT (c - 1) * $2::int + o, c, round((o * 731 % 1000)::numeric / 10, 1),
       timestamptz '2024-06-01+00' + o * interval '1 day', o % 2 = 0
     FROM generate_series(1, $1::int - 1) c, generate_series(1, $2::int) o`,
    [String(customers), String(orders)],
  );
  await adapter.query(
    `INSERT INTO "${t.item}" SELECT (o.id - 1) * $1::int + i, o.id, 'sku-' || o.id || '-' || i, (i * 7) % 5,
       ARRAY[i % 2 = 0, true], CASE WHEN i = 1 THEN NULL ELSE i / 3.0 END
     FROM "${t.order}" o, generate_series(1, $1::int) i`,
    [String(items)],
  );
  await adapter.query(`INSERT INTO "${t.card}" VALUES (1, 1, '4242')`, []);
}

/** The adapter with every statement it is sent recorded. */
export function counting(adapter: Adapter): Adapter & { log: string[] } {
  const log: string[] = [];
  return {
    log,
    query(sql: string, params: (string | null)[]): Promise<Result> {
      log.push(sql);
      return adapter.query(sql, params);
    },
    close: () => adapter.close(),
  };
}
