import { expect, test } from "bun:test";
import type { NativeTable } from "./types";
import {
  boxWidth,
  enumTables,
  erdLayout,
  erdLinks,
  typeLabel,
  loadPositions,
  savePositions,
} from "./erd-layout";

const table = (
  name: string,
  parents: string[] = [],
  extra: Partial<NativeTable> = {},
): NativeTable => ({
  name,
  storage: "Durable",
  columns: [
    { name: "id", data_type: "Int", nullable: false },
    ...parents.map((parent) => ({
      name: `${parent}_id`,
      data_type: "Int",
      nullable: true,
    })),
  ],
  primary_key: ["id"],
  foreign_keys: parents.map((parent) => ({
    columns: [`${parent}_id`],
    parent_table: parent,
    parent_columns: ["id"],
  })),
  ...extra,
});
const rank = (tables: NativeTable[]) =>
  Object.fromEntries(erdLayout(tables).map((node) => [node.name, node.rank]));

test("a referenced collection sits left of everything that references it", () => {
  expect(
    rank([
      table("comment", ["post", "user"]),
      table("post", ["user"]),
      table("user"),
    ]),
  ).toEqual({ user: 0, post: 1, comment: 2 });
});
test("cycles and self-references still place every collection once", () => {
  const nodes = erdLayout([
    table("a", ["b"]),
    table("b", ["a"]),
    table("tree", ["tree"]),
  ]);
  expect(nodes.map((node) => node.name).sort()).toEqual(["a", "b", "tree"]);
  expect(nodes.find((node) => node.name === "tree")!.rank).toBe(0);
});
test("boxes in one rank never overlap", () => {
  const nodes = erdLayout([table("a"), table("b"), table("c")]);
  for (let i = 1; i < nodes.length; i++)
    expect(nodes[i].y).toBeGreaterThanOrEqual(
      nodes[i - 1].y + nodes[i - 1].height,
    );
});
test("links skip unknown parents and draw an edge endpoint once", () => {
  const follows = table("follows", ["user"], {
    edge: {
      from_table: "user",
      to_table: "user",
      from_columns: ["user_id"],
      to_columns: ["other_id"],
    },
  });
  const links = erdLinks([table("user"), follows, table("orphan", ["gone"])]);
  expect(
    links.map((link) => [link.from, link.fromColumns[0], link.to, link.kind]),
  ).toEqual([
    ["follows", "user_id", "user", "foreign-key"],
    ["follows", "other_id", "user", "edge"],
  ]);
});
test("saved positions round-trip and corrupt ones are dropped", () => {
  const data = new Map<string, string>();
  const storage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
  savePositions(storage, "k", { a: { x: 1, y: 2 } });
  expect(loadPositions(storage, "k")).toEqual({ a: { x: 1, y: 2 } });
  data.set("studio-erd:k", '{"a":{"x":"1","y":2},"b":{"x":3,"y":4}}');
  expect(loadPositions(storage, "k")).toEqual({ b: { x: 3, y: 4 } });
  data.set("studio-erd:k", "{nope");
  expect(loadPositions(storage, "k")).toEqual({});
});

test("an enum in use is a box of its values, linked from the column that has its type", () => {
  const column = (name: string, data_type: string) => ({
    name,
    data_type,
    nullable: false,
  });
  const orders = {
    name: "orders",
    columns: [
      column("id", "bigint"),
      column("status", '"OrderStatus"'),
      column("tags", '"Tag"[]'),
      column("placed_at", "timestamp(3) with time zone"),
    ],
    primary_key: ["id"],
    storage: "Durable" as const,
  };
  const boxes = enumTables(
    [orders],
    [
      { name: "OrderStatus", values: ["open", "paid"] },
      { name: "Tag", values: ["a"] },
      { name: "Unused", values: ["x"] },
    ],
  );
  expect(boxes.map((b) => [b.name, b.columns.map((c) => c.name)])).toEqual([
    ["OrderStatus", ["open", "paid"]],
    ["Tag", ["a"]],
  ]);
  expect(
    erdLinks([orders, ...boxes]).map((l) => [l.fromColumns[0], l.to, l.kind]),
  ).toEqual([
    ["status", "OrderStatus", "enum"],
    ["tags", "Tag", "enum"],
  ]);
  // Types read as PostgreSQL's short names, and a box is wide enough for its longest row.
  expect(orders.columns.map((c) => typeLabel(c.data_type))).toEqual([
    "bigint",
    "OrderStatus",
    "Tag[]",
    "timestamptz",
  ]);
  const wide = {
    ...orders,
    columns: [
      column("a_rather_long_column_name", "timestamp without time zone"),
    ],
  };
  expect(boxWidth(wide)).toBeGreaterThan((25 + 9) * 7.4);
  expect(boxWidth(orders)).toBe(230);
});
