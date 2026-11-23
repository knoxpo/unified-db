import { ifNotIn } from "@codemirror/autocomplete";
import {
  SQLDialect,
  keywordCompletionSource,
  schemaCompletionSource,
  type SQLConfig,
} from "@codemirror/lang-sql";
import { quote, type Table } from "./types";

// Suggestions mirror the basic SQL subset; the Rust compiler still validates every statement.
export const unifiedSql = SQLDialect.define({
  keywords:
    "select from where insert into values update set delete create schema table index unique primary key not null references check constraint as join inner left outer cross on and or in is distinct group by having order asc desc nulls first last limit offset explain true false",
  builtin: "count sum avg min max coalesce",
  types:
    "text boolean bool integer int bigint decimal numeric real float double precision uuid json jsonb timestamp date time interval varchar bytea",
  specialVar: "?$",
});

export function completionConfig(
  tables: Table[],
  selected?: string,
): SQLConfig {
  const schema: Record<string, any> = Object.create(null);
  for (const table of tables) {
    const namespace =
      table.namespace ??
      (table.name.includes(".") ? table.name.split(".")[0] : "public");
    const local = table.name.split(".").at(-1)!;
    const entry = {
      self: {
        label: local,
        apply: quote(local),
        type: "class",
        detail: `table · ${table.storage === "Durable" ? "durable" : "memory only"}`,
      },
      children: table.columns.map((column) => ({
        label: column.name,
        apply: quote(column.name),
        type: "property",
        detail: `${table.name} · ${column.data_type}`,
        boost: 2,
      })),
    };
    if (namespace === "public") schema[local] = entry;
    else {
      schema[namespace] ??= {
        self: { label: namespace, apply: quote(namespace), type: "namespace" },
        children: Object.create(null),
      };
      schema[namespace].children[local] = entry;
    }
  }
  const table = tables.find((table) => table.name === selected);
  const namespace =
    table?.namespace ??
    (selected?.includes(".") ? selected.split(".")[0] : "public");
  return {
    dialect: unifiedSql,
    upperCaseKeywords: true,
    schema,
    defaultSchema: namespace !== "public" ? namespace : undefined,
    defaultTable: table ? table.name.split(".").at(-1) : undefined,
  };
}

export function completionSources(tables: Table[], selected?: string) {
  return [
    schemaCompletionSource(completionConfig(tables, selected)),
    keywordCompletionSource(unifiedSql, true),
  ].map((source) =>
    ifNotIn(["String", "LineComment", "BlockComment", "SpecialVar"], source),
  );
}
