import type { Cell } from "./types";

const csvField = (text: string) =>
  /[",\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
// A spreadsheet runs a cell that starts with one of these as a formula.
const inert = (text: string) => (/^[=+\-@\t\r]/.test(text) ? `'${text}` : text);
const number = /^-?\d+(\.\d+)?$/;

/** Rows as CSV. NULL is an empty field; a value that could run as a formula is quoted off. */
export function rowsToCsv(columns: string[], rows: Cell[][]): string {
  return [
    columns.map(inert),
    ...rows.map((row) =>
      row.map((cell) =>
        cell === null ? "" : number.test(cell) ? cell : inert(cell),
      ),
    ),
  ]
    .map((line) => line.map(csvField).join(","))
    .join("\r\n");
}

/** Rows as a JSON array of objects; values stay the text the server printed, or null. */
export function rowsToJson(columns: string[], rows: Cell[][]): string {
  return JSON.stringify(
    rows.map((row) => Object.fromEntries(columns.map((c, i) => [c, row[i]]))),
    null,
    2,
  );
}

export function download(name: string, type: string, text: string) {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
