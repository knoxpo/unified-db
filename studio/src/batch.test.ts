import { describe, expect, test } from "bun:test";
import { parse } from "lossless-json";
import {
  deleteBatch,
  duplicateBatch,
  patchBatch,
  primaryKeyOf,
  rowsToCsv,
  rowsToJson,
  selectionKeyOf,
} from "./batch";
import { encodeNative } from "./native";
import {
  defaultTablePrefs,
  loadTablePrefs,
  rangeSelection,
  saveTablePrefs,
} from "./data-table";

const big = parse('{"Int":9007199254740993}') as Record<string, unknown>;
const rows = [
  { id: big, title: { Text: "a" } },
  { id: { Int: 2 }, title: { Text: "b" } },
];

describe("batch operations", () => {
  test("delete is one atomic batch keyed by the exact primary key", () => {
    expect(encodeNative(deleteBatch("records", ["id"], rows))).toBe(
      '{"AtomicBatch":{"operations":[{"Delete":{"table":"records","key":[{"Int":9007199254740993}]}},{"Delete":{"table":"records","key":[{"Int":2}]}}]}}',
    );
  });
  test("patch sets one column on every row and refuses key columns", () => {
    expect(
      encodeNative(patchBatch("records", ["id"], rows, "title", { Text: "z" })),
    ).toBe(
      '{"AtomicBatch":{"operations":[{"Patch":{"table":"records","key":[{"Int":9007199254740993}],"changes":{"title":{"Text":"z"}}}},{"Patch":{"table":"records","key":[{"Int":2}],"changes":{"title":{"Text":"z"}}}}]}}',
    );
    expect(() => patchBatch("records", ["id"], rows, "id", { Int: 3 })).toThrow(
      "Primary key",
    );
  });
  test("duplicate drops only primary key columns", () => {
    expect(
      encodeNative(
        duplicateBatch(
          "t",
          ["a", "b"],
          [{ a: { Int: 1 }, b: { Int: 2 }, c: { Text: "x" }, d: "Null" }],
        ),
      ),
    ).toBe(
      '{"AtomicBatch":{"operations":[{"Insert":{"table":"t","row":{"c":{"Text":"x"},"d":"Null"}}}]}}',
    );
  });
  test("empty and oversized batches are rejected", () => {
    expect(() => deleteBatch("t", ["id"], [])).toThrow("1–1000");
    const many = Array.from({ length: 1001 }, (_, i) => ({ id: { Int: i } }));
    expect(() => deleteBatch("t", ["id"], many)).toThrow("1–1000");
    expect(deleteBatch("t", ["id"], many.slice(0, 1000))).toBeTruthy();
  });
  test("rows without a complete readable key are never selectable or batched", () => {
    expect(primaryKeyOf([], { id: { Int: 1 } })).toBeNull();
    expect(selectionKeyOf(["id"], { title: { Text: "x" } })).toBeNull();
    expect(selectionKeyOf(["id"], { id: "Null" })).toBeNull();
    expect(selectionKeyOf(["id"], rows[0])).toBe('[{"Int":9007199254740993}]');
    expect(() => deleteBatch("t", ["id"], [{ title: { Text: "x" } }])).toThrow(
      "primary key",
    );
  });
  test("CSV export keeps formula-leading text inert but numbers exact", () => {
    const cell = (kind: string, text: string) => ({ kind, text, raw: "" });
    expect(
      rowsToCsv(
        ["=a", "b", "c"],
        [
          [
            cell("Text", "=HYPERLINK(1)"),
            cell("Int", "-5"),
            cell("Text", "@x,y"),
          ],
        ],
      ),
    ).toBe("'=a,b,c\r\n'=HYPERLINK(1),-5,\"'@x,y\"");
  });
  test("exports keep exact values and quote CSV fields", () => {
    expect(rowsToJson(["id"], [rows[0]])).toBe(
      '[{"id":{"Int":9007199254740993}}]',
    );
    const cell = (text: string) => ({ kind: "Text", text, raw: "" });
    expect(
      rowsToCsv(
        ["a", "b,c"],
        [
          [cell('say "hi"'), cell("x\ny")],
          [cell("p"), cell("q")],
        ],
      ),
    ).toBe('a,"b,c"\r\n"say ""hi""","x\ny"\r\np,q');
  });
});

describe("table selection and preferences", () => {
  const order = ["a", "b", "c", "d", "e"];
  test("shift extends from the anchor in either direction", () => {
    expect(rangeSelection(order, ["b"], ["b", "d"], "b", true)).toEqual({
      value: ["b", "c", "d"],
      anchor: "d",
    });
    expect(rangeSelection(order, ["d"], ["d", "a"], "d", true).value).toEqual([
      "a",
      "b",
      "c",
      "d",
    ]);
  });
  test("shift on an unchecked row clears the range", () => {
    expect(
      rangeSelection(order, ["a", "b", "c", "d"], ["a", "b", "d"], "a", true)
        .value,
    ).toEqual(["d"]);
  });
  test("without shift or anchor only the clicked row changes", () => {
    expect(rangeSelection(order, ["a"], ["a", "d"], "a", false)).toEqual({
      value: ["a", "d"],
      anchor: "d",
    });
    expect(rangeSelection(order, [], ["c"], null, true)).toEqual({
      value: ["c"],
      anchor: "c",
    });
  });
  test("select all passes through untouched", () => {
    expect(rangeSelection(order, ["a"], order, "a", true).value).toEqual(order);
  });
  test("preferences round-trip and reject corrupt values", () => {
    const data = new Map<string, string>();
    const storage = {
      getItem: (key: string) => data.get(key) ?? null,
      setItem: (key: string, value: string) => void data.set(key, value),
    };
    const prefs = {
      widths: { id: 120 },
      hidden: ["x"],
      density: "compact" as const,
    };
    saveTablePrefs(storage, "t", prefs);
    expect(loadTablePrefs(storage, "t")).toEqual(prefs);
    data.set(
      "studio-table:t",
      '{"widths":{"a":5,"b":"9","c":200},"hidden":[1,"y"],"density":"huge"}',
    );
    expect(loadTablePrefs(storage, "t")).toEqual({
      widths: { c: 200 },
      hidden: ["y"],
      density: "comfortable",
    });
    data.set("studio-table:t", "{not json");
    expect(loadTablePrefs(storage, "t")).toEqual(defaultTablePrefs());
    const throwing = {
      getItem: () => {
        throw Error("blocked");
      },
      setItem: () => {
        throw Error("blocked");
      },
    };
    expect(loadTablePrefs(throwing, "t")).toEqual(defaultTablePrefs());
    expect(() => saveTablePrefs(throwing, "t", prefs)).not.toThrow();
  });
});
