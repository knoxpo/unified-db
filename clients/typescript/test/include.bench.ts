// Round trips and timings of include reads on PostgreSQL: the single statement the runtime
// sends now ("joined") against one statement per relation level ("batched", what a backend
// without textReader still reads). Creates, fills and drops its own tables.
//
//   UDB_PG_URL=postgres://… node test/include.bench.ts [customers] [orders] [items] [runs]
import { Orm } from "../runtime/orm.ts";
import { connect } from "../runtime/postgres.ts";
import { adapter } from "./adapter.ts";
import { counting, create, drop, fill, schema } from "./orders.ts";

const url = process.env.UDB_PG_URL;
if (!url) throw new Error("set UDB_PG_URL to a PostgreSQL 17+ database");
const [customers, orders, items, runs] = process.argv.slice(2).map(Number);
const size = { customers: customers || 200, orders: orders || 10, items: items || 5, runs: runs || 30 };

const cases: [string, unknown][] = [
  ["50 customers → orders → items", { take: 50, include: { orders: { include: { items: true } } } }],
  ["every customer → orders → items", { include: { orders: { include: { items: true } } } }],
  ["50 customers → latest 3 orders → items", { take: 50, include: { orders: { orderBy: { placed: "desc" }, take: 3, include: { items: true } } } }],
  [
    "same, 1 selected column per level",
    { take: 50, select: { name: true }, include: { orders: { orderBy: { placed: "desc" }, take: 3, select: { total: true }, include: { items: { select: { sku: true } } } } } },
  ],
  ["one customer by key → orders → items", null],
];

const id = `${process.pid}_${Date.now() % 100000}`;
const setup = await adapter(url);
await create(setup, id);
const wire = counting(await adapter(url));
const joined = await connect(wire, schema(id));
const client = joined.client;
const batched = new Orm({ execute: (t, o, i) => client.execute(t, o, i) }, joined.schema);
try {
  await fill(setup, id, size.customers, size.orders, size.items);
  await setup.query("ANALYZE", []);
  console.log(`${size.customers} customers × ${size.orders} orders × ${size.items} items, median of ${size.runs} runs\n`);
  console.log("| read | batched: statements | batched: ms | joined: statements | joined: ms |");
  console.log("|---|---:|---:|---:|---:|");
  for (const [name, args] of cases) {
    const read = (orm: Orm) =>
      args === null
        ? orm.findUnique("Customer", { where: { id: 1 }, include: { orders: { include: { items: true } } } })
        : orm.findMany("Customer", args);
    const measure = async (orm: Orm) => {
      for (let i = 0; i < 3; i++) await read(orm);
      wire.log.length = 0;
      await read(orm);
      const statements = wire.log.length;
      const times: number[] = [];
      for (let i = 0; i < size.runs; i++) {
        const start = performance.now();
        await read(orm);
        times.push(performance.now() - start);
      }
      times.sort((a, b) => a - b);
      return [statements, times[Math.floor(times.length / 2)].toFixed(2)];
    };
    const [bs, bt] = await measure(batched);
    const [js, jt] = await measure(joined);
    console.log(`| ${name} | ${bs} | ${bt} | ${js} | ${jt} |`);
  }
} finally {
  (client as { close?(): void }).close?.();
  await drop(setup, id);
  await setup.close();
}
