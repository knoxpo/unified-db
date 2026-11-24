import { maxColumnWidth, minColumnWidth } from "./column-resize";

export type Density = "comfortable" | "compact";
export type TablePrefs = {
  widths: Record<string, number>;
  hidden: string[];
  density: Density;
};
type Store = Pick<Storage, "getItem" | "setItem">;

export const defaultTablePrefs = (): TablePrefs => ({
  widths: {},
  hidden: [],
  density: "comfortable",
});
const prefsKey = (key: string) => `studio-table:${key}`;

export function loadTablePrefs(storage: Store | undefined, key: string) {
  const prefs = defaultTablePrefs();
  try {
    const saved = JSON.parse(storage?.getItem(prefsKey(key)) ?? "null");
    if (!saved || typeof saved !== "object") return prefs;
    if (saved.widths && typeof saved.widths === "object")
      for (const [column, width] of Object.entries(saved.widths))
        if (
          typeof width === "number" &&
          width >= minColumnWidth &&
          width <= maxColumnWidth
        )
          prefs.widths[column] = width;
    if (Array.isArray(saved.hidden))
      prefs.hidden = saved.hidden.filter(
        (column: unknown) => typeof column === "string",
      );
    if (saved.density === "compact") prefs.density = "compact";
  } catch {}
  return prefs;
}

export function saveTablePrefs(
  storage: Store | undefined,
  key: string,
  prefs: TablePrefs,
) {
  try {
    storage?.setItem(prefsKey(key), JSON.stringify(prefs));
  } catch {}
}

// Shift on a row checkbox applies that row's new state to every row between it and the anchor.
export function rangeSelection(
  order: string[],
  previous: string[],
  next: string[],
  anchor: string | null,
  shift: boolean,
): { value: string[]; anchor: string | null } {
  const added = next.filter((key) => !previous.includes(key));
  const removed = previous.filter((key) => !next.includes(key));
  const changed = [...added, ...removed];
  if (changed.length !== 1) return { value: next, anchor };
  const target = changed[0];
  const from = anchor === null ? -1 : order.indexOf(anchor);
  const to = order.indexOf(target);
  if (!shift || from < 0 || to < 0) return { value: next, anchor: target };
  const span = order.slice(Math.min(from, to), Math.max(from, to) + 1);
  const value = added.length
    ? [...new Set([...previous, ...span])]
    : previous.filter((key) => !span.includes(key));
  return { value: order.filter((key) => value.includes(key)), anchor: target };
}
