import { expect, test } from "bun:test";
import {
  CompletionContext,
  type CompletionSource,
} from "@codemirror/autocomplete";
import { EditorState } from "@codemirror/state";
import {
  completionConfig,
  completionSources,
  unifiedSql,
} from "./sql-completion";
import type { Table } from "./types";

const tables: Table[] = [
  {
    name: "projects",
    primary_key: ["id"],
    storage: "Durable",
    columns: [
      { name: "id", data_type: "Int", nullable: false },
      { name: "name", data_type: "Text", nullable: false },
    ],
  },
  {
    name: "events",
    primary_key: ["id"],
    storage: "MemoryOnly",
    columns: [
      { name: "id", data_type: "Int", nullable: false },
      { name: "payload", data_type: "Json", nullable: true },
    ],
  },
];

async function suggestions(
  source: CompletionSource,
  document: string,
  explicit = false,
) {
  const cursor = document.indexOf("|");
  const doc = document.replace("|", "");
  const state = EditorState.create({ doc, extensions: [unifiedSql.extension] });
  return await source(new CompletionContext(state, cursor, explicit));
}

test("suggests supported SQL keywords without introducing unsupported language features", async () => {
  const source = completionSources(tables, "projects")[1];
  const result = await suggestions(source, "SEL|");
  expect(result?.options.map((option) => option.label)).toContain("SELECT");
  for (const unsupported of ["RETURNING", "WINDOW", "WITH", "UNION"]) {
    expect(result?.options.map((option) => option.label)).not.toContain(
      unsupported,
    );
  }
});

test("authorized catalog supplies table names, selected columns, aliases, and quoted identifiers", async () => {
  const source = completionSources(tables, "projects")[0];
  const top = await suggestions(source, "SELECT na|");
  expect(top?.options.map((option) => option.label)).toContain("name");
  expect(top?.options.map((option) => option.label)).toContain("projects");
  expect(top?.options.map((option) => option.label)).not.toContain("payload");
  expect(top?.options.find((option) => option.label === "name")?.apply).toBe(
    '"name"',
  );
  expect(
    top?.options.find((option) => option.label === "projects")?.apply,
  ).toBe('"projects"');
  const alias = await suggestions(source, "SELECT p.na| FROM projects AS p");
  expect(alias?.options.map((option) => option.label)).toEqual(["id", "name"]);
  const event = await suggestions(source, "SELECT e.pa| FROM events e");
  expect(event?.options.map((option) => option.label)).toContain("payload");
  const quoted = await suggestions(source, 'SELECT "na|" FROM projects');
  expect(quoted?.options.map((option) => option.label)).toContain('"name"');
  expect(quoted?.to).toBe('SELECT "na"'.length);
});

test("metadata refresh withdraws previous table and column completions", async () => {
  const source = completionSources([tables[1]], "projects")[0];
  const result = await suggestions(source, "SELECT |", true);
  const names = result?.options.map((option) => option.label);
  expect(names).toContain("events");
  expect(names).not.toContain("projects");
  expect(names).not.toContain("name");
  expect(
    completionConfig([tables[1]], "projects").defaultTable,
  ).toBeUndefined();
});

test("automatic and explicit completion never changes strings, comments, or parameters", async () => {
  for (const source of completionSources(tables, "projects")) {
    for (const doc of [
      "SELECT 'na|me'",
      "SELECT 'it''s na|me'",
      "-- SEL|",
      "/* SELECT na| */",
      "SELECT $1|",
      "SELECT ?|",
      "SELECT $name|",
    ]) {
      expect(await suggestions(source, doc)).toBeNull();
      expect(await suggestions(source, doc, true)).toBeNull();
    }
  }
});

test("namespace completions use two SQL identifiers and stay within authorized catalog", async () => {
  const scoped = [
    { ...tables[0], name: "reporting.projects", namespace: "reporting" },
  ];
  const source = completionSources(scoped, "reporting.projects")[0];
  const from = await suggestions(source, "SELECT * FROM reporting.|");
  expect(
    from?.options.find((option) => option.label === "projects")?.apply,
  ).toBe('"projects"');
  const column = await suggestions(
    source,
    "SELECT p.na| FROM reporting.projects p",
  );
  expect(column?.options.map((option) => option.label)).toContain("name");
  const local = await suggestions(source, "SELECT * FROM pro|");
  expect(
    local?.options.find((option) => option.label === "projects")?.apply,
  ).toBe('"projects"');
  expect(completionConfig(scoped, "reporting.projects").defaultSchema).toBe(
    "reporting",
  );
});
