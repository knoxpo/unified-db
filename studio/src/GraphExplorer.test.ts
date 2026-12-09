import { expect, test } from "bun:test";
import { graphLayout } from "./GraphExplorer";

const node = (table: string, id: number) => ({ table, key: [id], row: {} });
const edge = (from: number, to: number) => ({
  from_table: "post",
  from: [from],
  to_table: "author",
  to: [to],
  label: "author",
});

test("records one reference apart sit in neighbouring columns, each once", () => {
  const layout = graphLayout({
    nodes: [
      node("author", 1),
      node("post", 10),
      node("post", 11),
      node("post", 10),
    ],
    edges: [edge(10, 1), edge(11, 1), edge(99, 1)],
    partial: false,
  });
  expect(layout.nodes.map((n) => [n.table, n.x])).toEqual([
    ["author", 30],
    ["post", 260],
    ["post", 260],
  ]);
  // An edge to a record that is not shown is counted, not drawn.
  expect([layout.edges.length, layout.omittedEdges]).toEqual([2, 1]);
});
