import { expect, test } from "bun:test";
import { highlightSql, highlightClient } from "./highlight";

const classes = (tokens: { text: string; cls?: string }[], text: string) =>
  tokens.find((t) => t.text === text)?.cls ?? "";

test("highlighting loses no text and marks SQL keywords, strings and numbers", () => {
  const sql = `WITH RECURSIVE walk AS (SELECT 'a''b'::text, 25 FROM "public"."t") SELECT 1`;
  const tokens = highlightSql(sql);
  expect(tokens.map((t) => t.text).join("")).toBe(sql);
  expect(classes(tokens, "SELECT")).toContain("tok-keyword");
  expect(
    tokens.some(
      (t) => t.cls?.includes("tok-string") && t.text.startsWith("'a"),
    ),
  ).toBe(true);
  expect(classes(tokens, "25")).toContain("tok-number");
});

test("the client query keeps its text, and a quote inside a string stays in it", () => {
  const ts = `// note\nconst records = await db.post.findMany({\n  where: { title: "a\\"; drop" },\n  take: 25,\n});\n`;
  const tokens = highlightClient(ts);
  expect(tokens.map((t) => t.text).join("")).toBe(ts);
  expect(classes(tokens, '"a\\"; drop"')).toBe("tok-string");
  expect(classes(tokens, "await")).toBe("tok-keyword");
  expect(classes(tokens, "findMany")).toContain("tok-function");
  expect(classes(tokens, "take")).toBe("tok-propertyName");
  expect(classes(tokens, "// note")).toBe("tok-comment");
});
