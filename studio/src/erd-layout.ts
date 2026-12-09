import type { NativeTable } from "./types";

export const BOX_WIDTH = 230;
export const HEADER = 30;
export const ROW = 22;
const GAP_X = 110;
const GAP_Y = 32;

export type ErdNode = {
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  rank: number;
};
export type ErdLink = {
  /** The collection that holds the referencing columns: the "many" side. */
  from: string;
  fromColumns: string[];
  /** The referenced collection: the "one" side. */
  to: string;
  toColumns: string[];
  kind: "foreign-key" | "edge" | "enum";
};

const SHORT: [RegExp, string][] = [
  [/^timestamp(\(\d+\))? with time zone/, "timestamptz"],
  [/^timestamp(\(\d+\))? without time zone/, "timestamp"],
  [/^time(\(\d+\))? with time zone/, "timetz"],
  [/^time(\(\d+\))? without time zone/, "time"],
  [/^character varying/, "varchar"],
  [/^double precision/, "float8"],
];
/** A column type as the diagram spells it: PostgreSQL's short names, an enum without quotes. */
export const typeLabel = (type: unknown): string => {
  if (typeof type !== "string") return "?";
  let label = type.replaceAll('"', "");
  for (const [long, short] of SHORT) label = label.replace(long, short);
  return label;
};
const enumOf = (type: string) =>
  type.replaceAll('"', "").replace(/(\[\])+$/, "");

/** The enums some column uses, as boxes that list their values. */
export function enumTables(
  tables: NativeTable[],
  enums: { name: string; values: string[] }[],
): NativeTable[] {
  const used = new Set(
    tables.flatMap((t) => t.columns.map((c) => enumOf(c.data_type))),
  );
  return enums
    .filter((e) => used.has(e.name))
    .map((e) => ({
      name: e.name,
      kind: "enum" as const,
      columns: e.values.map((value) => ({
        name: value,
        data_type: "",
        nullable: false,
      })),
      primary_key: [],
      storage: "Durable" as const,
    }));
}

// ponytail: widths from character counts of the monospace rows, not measured text.
export function boxWidth(table: NativeTable): number {
  const rows = table.columns.map(
    (c) => c.name.length + typeLabel(c.data_type).length + 6,
  );
  return Math.max(
    BOX_WIDTH,
    table.name.length * 8.5 + 70,
    ...rows.map((n) => n * 7.4 + 24),
  );
}

export function erdLinks(tables: NativeTable[]): ErdLink[] {
  const known = new Set(tables.map((table) => table.name));
  const enums = new Set(
    tables.filter((t) => t.kind === "enum").map((t) => t.name),
  );
  const links: ErdLink[] = [];
  for (const table of tables) {
    for (const column of table.kind === "enum" ? [] : table.columns)
      if (enums.has(enumOf(column.data_type)))
        links.push({
          from: table.name,
          fromColumns: [column.name],
          to: enumOf(column.data_type),
          toColumns: [],
          kind: "enum",
        });
    for (const key of table.foreign_keys ?? [])
      links.push({
        from: table.name,
        fromColumns: key.columns,
        to: key.parent_table,
        toColumns: key.parent_columns,
        kind: "foreign-key",
      });
    if (table.edge)
      for (const side of ["from", "to"] as const)
        links.push({
          from: table.name,
          fromColumns: table.edge[`${side}_columns`],
          to: table.edge[`${side}_table`],
          toColumns:
            tables.find((item) => item.name === table.edge![`${side}_table`])
              ?.primary_key ?? [],
          kind: "edge",
        });
  }
  // An edge's endpoints are usually also foreign keys; draw each pair of columns once.
  const seen = new Set<string>();
  return links.filter((link) => {
    const id = `${link.from}|${link.fromColumns.join(",")}|${link.to}`;
    if (!known.has(link.to) || seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

/**
 * Referenced collections sit left of the collections that reference them. A collection's
 * rank is its longest chain of references; a reference that closes a cycle is ignored.
 */
export function erdLayout(tables: NativeTable[]): ErdNode[] {
  const parents = new Map<string, string[]>();
  for (const table of tables) parents.set(table.name, []);
  for (const link of erdLinks(tables))
    if (link.from !== link.to) parents.get(link.from)!.push(link.to);
  const ranks = new Map<string, number>();
  const visiting = new Set<string>();
  const rank = (name: string): number => {
    const known = ranks.get(name);
    if (known !== undefined) return known;
    if (visiting.has(name)) return -1;
    visiting.add(name);
    const value =
      1 + Math.max(-1, ...parents.get(name)!.map((parent) => rank(parent)));
    visiting.delete(name);
    ranks.set(name, value);
    return value;
  };
  const columns: NativeTable[][] = [];
  for (const table of [...tables].sort((a, b) => a.name.localeCompare(b.name)))
    (columns[rank(table.name)] ??= []).push(table);
  const nodes: ErdNode[] = [];
  let x = 0;
  columns.forEach((column, index) => {
    let y = 0;
    const width = Math.max(BOX_WIDTH, ...(column ?? []).map(boxWidth));
    for (const table of column ?? []) {
      const height = HEADER + Math.max(1, table.columns.length) * ROW + 6;
      nodes.push({
        name: table.name,
        x,
        y,
        width,
        height,
        rank: index,
      });
      y += height + GAP_Y;
    }
    x += width + GAP_X;
  });
  return nodes;
}

type Point = { x: number; y: number };
export type Positions = Record<string, Point>;

export function loadPositions(
  storage: Pick<Storage, "getItem">,
  key: string,
): Positions {
  try {
    const value = JSON.parse(storage.getItem(`studio-erd:${key}`) ?? "{}");
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    return Object.fromEntries(
      Object.entries(value).filter(
        ([, point]: [string, any]) =>
          Number.isFinite(point?.x) && Number.isFinite(point?.y),
      ),
    ) as Positions;
  } catch {
    return {};
  }
}
export function savePositions(
  storage: Pick<Storage, "setItem">,
  key: string,
  positions: Positions,
) {
  try {
    storage.setItem(`studio-erd:${key}`, JSON.stringify(positions));
  } catch {
    // Positions are a convenience; a blocked store just means the default layout.
  }
}
