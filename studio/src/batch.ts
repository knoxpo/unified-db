import { encodeNative } from "./native";
import { modelBatch } from "./ModelPanels";
import type { Cell } from "./types";

type Row = Record<string, unknown>;

export function primaryKeyOf(primaryKey: string[], row: Row): unknown[] | null {
  if (!primaryKey.length) return null;
  const key = primaryKey.map((name) => row[name]);
  return key.some((value) => value === undefined || value === "Null")
    ? null
    : key;
}

export function selectionKeyOf(primaryKey: string[], row: Row): string | null {
  const key = primaryKeyOf(primaryKey, row);
  return key ? encodeNative(key) : null;
}

function keys(primaryKey: string[], rows: Row[]): unknown[][] {
  return rows.map((row) => {
    const key = primaryKeyOf(primaryKey, row);
    if (!key)
      throw Error(
        "Every selected record needs a complete readable primary key.",
      );
    return key;
  });
}

export function deleteBatch(table: string, primaryKey: string[], rows: Row[]) {
  return modelBatch(
    keys(primaryKey, rows).map((key) => ({ Delete: { table, key } })),
  );
}

export function patchBatch(
  table: string,
  primaryKey: string[],
  rows: Row[],
  column: string,
  value: unknown,
) {
  if (primaryKey.includes(column))
    throw Error("Primary key columns can't be set in a batch.");
  return modelBatch(
    keys(primaryKey, rows).map((key) => ({
      Patch: { table, key, changes: { [column]: value } },
    })),
  );
}

// The copies leave out the primary key; the core assigns one or rejects the whole batch.
export function duplicateBatch(
  table: string,
  primaryKey: string[],
  rows: Row[],
) {
  return modelBatch(
    rows.map((row) => ({
      Insert: {
        table,
        row: Object.fromEntries(
          Object.entries(row).filter(([name]) => !primaryKey.includes(name)),
        ),
      },
    })),
  );
}

export function rowsToJson(columns: string[], rows: Row[]): string {
  return `[${rows
    .map((row) =>
      encodeNative(
        Object.fromEntries(columns.map((name) => [name, row[name]])),
      ),
    )
    .join(",")}]`;
}

const csvField = (text: string) =>
  /[",\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;

const numericKinds = new Set(["Int", "Decimal", "Float"]);
// Spreadsheets run cells starting with these as formulas; numbers stay exact.
const inert = (text: string) => (/^[=+\-@\t\r]/.test(text) ? `'${text}` : text);
const inertText = (cell: Cell) =>
  numericKinds.has(cell.kind) ? cell.text : inert(cell.text);

export function rowsToCsv(columns: string[], rows: Cell[][]): string {
  return [columns.map(inert), ...rows.map((row) => row.map(inertText))]
    .map((line) => line.map(csvField).join(","))
    .join("\r\n");
}
