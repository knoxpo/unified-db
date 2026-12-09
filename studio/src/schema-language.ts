import { StreamLanguage } from "@codemirror/language";

export type SchemaOption = { label: string; type: string; detail?: string };

const option =
  (type: string) =>
  (label: string, detail?: string): SchemaOption => ({ label, type, detail });
const keyword = option("keyword");
const scalar = option("type");

const blocks = [
  keyword("model", "a collection"),
  keyword("enum", "a fixed set of values"),
  keyword("type", "the shape of a JSON field"),
];
const scalars = [
  "Bool",
  "Int",
  "Float",
  "Text",
  "Bytes",
  "Uuid",
  "Timestamp",
  "Date",
  "Time",
  "Interval",
  "Json",
  "File",
].map((name) => scalar(name));
const fieldAttributes = [
  ["@id", "single-field primary key"],
  ["@unique", "unique constraint"],
  ["@default(", "uuid(), now() or a literal"],
  ["@map(", "column name"],
  ["@was(", "earlier column name: plans a rename"],
  ["@relation(", "foreign key on this model"],
  ["@edge(", "graph edge end, or a traversal: Edge.end"],
  ["@min(", "JSON type member lower bound"],
  ["@max(", "JSON type member upper bound"],
].map(([label, detail]) => option("property")(label, detail));
const modelAttributes = [
  ["@@id([", "composite primary key"],
  ["@@unique([", "unique constraint"],
  ["@@index([", "ordered index"],
  ["@@jsonIndex(", "JSON path index"],
  ["@@search(", "full-text index"],
  ["@@map(", "collection name"],
  ["@@namespace(", "namespace"],
  ["@@check(", "row condition"],
  ["@@storage(MemoryOnly)", "memory-only collection"],
  ["@@partition(", "stored in pieces by one field: range, list or hash"],
  ["@@tenant", "one copy of the table per tenant"],
  ["@@shard(", "spread over Citus nodes: key or reference"],
  ["@@was(", "earlier collection name"],
].map(([label, detail]) => option("property")(label, detail));
const argumentsAndValues = [
  "fields:",
  "references:",
  "onDelete:",
  "name:",
  "unique:",
  "type:",
  "from:",
  "fromFields:",
  "to:",
  "toFields:",
  "facets:",
  "sort:",
  "typo:",
  "Restrict",
  "Cascade",
  "SetNull",
  "uuid()",
  "now()",
  "true",
  "false",
  "Asc",
  "Desc",
].map((label) => option(label.endsWith(":") ? "property" : "constant")(label));

/** What the schema language allows at `position`; null where any name is free text. */
export function schemaCompletions(
  source: string,
  position: number,
  explicit = false,
): { from: number; options: SchemaOption[] } | null {
  const lineStart = source.lastIndexOf("\n", position - 1) + 1;
  const before = source.slice(lineStart, position);
  if (before.includes("//")) return null;
  const word = /@{0,2}\w*$/.exec(before)![0];
  if (!word && !explicit) return null;
  const from = position - word.length;
  const head = before.slice(0, before.length - word.length);
  if (word.startsWith("@@")) return { from, options: modelAttributes };
  if (word.startsWith("@")) return { from, options: fieldAttributes };
  const earlier = source.slice(0, lineStart);
  const depth = earlier.split("{").length - earlier.split("}").length;
  if (depth <= 0) return head.trim() ? null : { from, options: blocks };
  if (head.lastIndexOf("(") > head.lastIndexOf(")"))
    return { from, options: argumentsAndValues };
  if (!/^\s*\w+\s+$/.test(head)) return null;
  const declared = [...source.matchAll(/^(model|enum|type)\s+(\w+)/gm)].map(
    (match) =>
      option(match[1] === "model" ? "class" : "enum")(match[2], match[1]),
  );
  return { from, options: [...scalars, ...declared] };
}

export const schemaLanguage = StreamLanguage.define<{ depth: number }>({
  startState: () => ({ depth: 0 }),
  token(stream, state) {
    if (stream.eatSpace()) return null;
    if (stream.match("//")) {
      stream.skipToEnd();
      return "comment";
    }
    if (stream.match(/^"(?:[^"\\]|\\.)*"?/)) return "string";
    if (stream.match(/^@@?\w+/)) return "meta";
    if (stream.match(/^-?\d+(?:\.\d+)?/)) return "number";
    if (stream.match(/^(?:model|enum|type)\b/) && state.depth === 0)
      return "keyword";
    if (stream.match(/^[A-Z]\w*/)) return "typeName";
    if (stream.match(/^\w+/)) return "variableName";
    const next = stream.next();
    if (next === "{") state.depth++;
    if (next === "}") state.depth = Math.max(0, state.depth - 1);
    return "punctuation";
  },
  indent: (state, after, context) =>
    Math.max(0, state.depth - (after.startsWith("}") ? 1 : 0)) * context.unit,
  languageData: { commentTokens: { line: "//" } },
});
