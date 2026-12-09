import { expect, test } from "bun:test";
import { rowsToCsv, rowsToJson } from "./batch";

test("CSV quotes what needs it and never hands a spreadsheet a formula", () => {
  expect(
    rowsToCsv(
      ["id", "=name"],
      [
        ["1", 'a "b", c'],
        ["-2.5", "=SUM(A1)"],
        ["3", null],
        ["4", "-not a number"],
      ],
    ),
  ).toBe(
    [
      "id,'=name",
      '1,"a ""b"", c"',
      "-2.5,'=SUM(A1)",
      "3,",
      "4,'-not a number",
    ].join("\r\n"),
  );
});

test("JSON keeps null apart from empty text", () => {
  expect(
    JSON.parse(
      rowsToJson(
        ["id", "note"],
        [
          ["1", null],
          ["2", ""],
        ],
      ),
    ),
  ).toEqual([
    { id: "1", note: null },
    { id: "2", note: "" },
  ]);
});
