import type { NativeTable } from "./CollectionForm";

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
  kind: "foreign-key" | "edge";
};

export const typeLabel = (type: unknown): string =>
  typeof type === "string"
    ? type
    : type && typeof type === "object"
      ? (Object.keys(type)[0] ?? "?")
      : "?";

export function erdLinks(tables: NativeTable[]): ErdLink[] {
  const known = new Set(tables.map((table) => table.name));
  const links: ErdLink[] = [];
  for (const table of tables) {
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
  columns.forEach((column, index) => {
    let y = 0;
    for (const table of column ?? []) {
      const height = HEADER + Math.max(1, table.columns.length) * ROW + 6;
      nodes.push({
        name: table.name,
        x: index * (BOX_WIDTH + GAP_X),
        y,
        width: BOX_WIDTH,
        height,
        rank: index,
      });
      y += height + GAP_Y;
    }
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
