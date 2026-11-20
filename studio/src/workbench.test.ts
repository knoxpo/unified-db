import { expect, test } from "bun:test";
import { menuPosition } from "./Select";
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

test("dropdowns flip and stay within the viewport for both alignments", () => {
  for (const viewport of [
    { width: 1440, height: 900 },
    { width: 390, height: 844 },
    { width: 320, height: 360 },
  ]) {
    for (const align of ["start", "end"] as const) {
      for (const count of [1, 3, 100]) {
        for (const top of [42, viewport.height - 44]) {
          const anchor = {
            top,
            bottom: top + 28,
            left: viewport.width - 100,
            right: viewport.width - 12,
            width: 88,
          };
          const menu = menuPosition(anchor, viewport, count, align);
          expect(menu.left).toBeGreaterThanOrEqual(8);
          expect(menu.left + menu.width).toBeLessThanOrEqual(
            viewport.width - 8,
          );
          expect(menu.top).toBeGreaterThanOrEqual(8);
          expect(menu.top + menu.maxHeight).toBeLessThanOrEqual(
            viewport.height - 8,
          );
          expect(menu.maxHeight).toBeGreaterThan(0);
          if (top === 42 && count <= 3)
            expect(menu.top).toBeGreaterThanOrEqual(anchor.bottom);
          if (top === viewport.height - 44)
            expect(menu.top + menu.maxHeight).toBeLessThanOrEqual(anchor.top);
        }
      }
    }
  }
});
