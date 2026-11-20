import { expect, test } from "bun:test";
import { EditorState } from "@codemirror/state";
import { syntaxTree, highlightingFor } from "@codemirror/language";
import { highlightTree, tags } from "@lezer/highlight";
import { unifiedSql } from "./sql-completion";
import { sqlHighlightStyle, sqlSyntaxHighlighting } from "./SqlEditor";

function tokens(doc: string) {
  const state = EditorState.create({
    doc,
    extensions: [unifiedSql.extension, sqlSyntaxHighlighting],
  });
  const spans: Array<{
    from: number;
    to: number;
    text: string;
    classes: string;
  }> = [];
  highlightTree(syntaxTree(state), sqlHighlightStyle, (from, to, classes) =>
    spans.push({ from, to, text: doc.slice(from, to), classes }),
  );
  return { state, spans };
}
test("SQL grammar produces distinct highlighting for keywords, types, strings, numbers and comments", () => {
  const { state, spans } = tokens(
    "SELECT CAST(42 AS INTEGER), 'hello' FROM projects -- comment\nWHERE id = $1;",
  );
  const expected = [
    { text: "SELECT", tag: tags.keyword },
    { text: "INTEGER", tag: tags.typeName },
    { text: "42", tag: tags.number },
    { text: "'hello'", tag: tags.string },
    { text: "-- comment", tag: tags.lineComment },
  ];
  const classes = expected.map(({ text, tag }) => {
    const span = spans.find((span) => span.text === text);
    expect(span).toBeDefined();
    const style = sqlHighlightStyle.style([tag]);
    expect(style).toBeTruthy();
    expect(span!.classes).toContain(style!);
    expect(highlightingFor(state, [tag])).toBe(style);
    return style;
  });
  expect(new Set(classes).size).toBe(5);
  expect(sqlHighlightStyle.module).not.toBeNull();
});
test("keyword-like text inside escaped SQL strings and comments stays in its lexical token range", () => {
  const source =
    "SELECT 'can''t SELECT 42' AS \"from\" /* INSERT 100 */ -- DELETE 8\nFROM projects";
  const { spans } = tokens(source);
  const from = source.indexOf("'"),
    to = source.indexOf(" AS");
  const strings = spans.filter((span) => span.from >= from && span.to <= to);
  expect(strings.map((span) => span.text).join("")).toBe("'can''t SELECT 42'");
  for (const string of strings)
    expect(string.classes).toContain(sqlHighlightStyle.style([tags.string])!);
  for (const literal of ["/* INSERT 100 */", "-- DELETE 8"]) {
    const comment = spans.find((span) => span.text === literal);
    expect(comment?.classes).toContain(
      sqlHighlightStyle.style([tags.comment])!,
    );
    expect(
      spans.filter(
        (span) => span.from > comment!.from && span.to < comment!.to,
      ),
    ).toHaveLength(0);
  }
  const identifier = spans.find((span) => span.text === '"from"');
  expect(identifier?.classes).toContain(
    sqlHighlightStyle.style([tags.special(tags.string)])!,
  );
  expect(identifier?.classes).not.toBe(strings[0].classes);
});
test("parameters and builtins remain distinct from literals without changing the query", () => {
  const source =
    "SELECT count(id), $1 FROM projects WHERE id >= 9007199254740993;";
  const { state, spans } = tokens(source);
  expect(state.doc.toString()).toBe(source);
  expect(spans.find((span) => span.text === "count")?.classes).toContain(
    sqlHighlightStyle.style([tags.standard(tags.name)])!,
  );
  expect(spans.find((span) => span.text === "$1")?.classes).toContain(
    sqlHighlightStyle.style([tags.special(tags.name)])!,
  );
  expect(
    spans.find((span) => span.text === "9007199254740993")?.classes,
  ).toContain(sqlHighlightStyle.style([tags.number])!);
});
