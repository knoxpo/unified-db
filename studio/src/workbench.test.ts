import { expect, test } from "bun:test";
import { tableQuery, type Table } from "./types";

test("table SQL uses the selected table's readable columns and quoted identifiers", () => {
  const table: Table = {
    name: 'project"notes',
    columns: [{ name: 'title"text', data_type: "Text", nullable: false }],
    primary_key: [],
    storage: "Durable",
  };
  expect(tableQuery(table)).toBe(
    'SELECT "title""text"\nFROM "project""notes"\nLIMIT 25;',
  );
  expect(tableQuery()).toBe("SELECT 1;");
  expect(tableQuery({ ...table, columns: [] })).toBe(
    'SELECT *\nFROM "project""notes"\nLIMIT 25;',
  );
});
