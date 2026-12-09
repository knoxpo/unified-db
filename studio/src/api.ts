import { studioFetch } from "./auth";
import type { Cell, Reply } from "./types";

export type Action =
  | { action: "sources" }
  | { action: "catalog" | "diagrams"; datasource: string }
  | {
      action: "browse";
      datasource: string;
      table: string;
      page: number;
      page_size: number;
      sort: string | null;
      descending: boolean;
    }
  | { action: "query"; datasource: string; query: string }
  | {
      action: "insert" | "update" | "delete";
      datasource: string;
      table: string;
      key?: Record<string, Cell>;
      keys?: Record<string, Cell>[];
      values?: Record<string, Cell>;
    }
  | {
      action: "graph";
      datasource: string;
      table: string;
      key?: Record<string, Cell>;
      hops: number;
      inbound: boolean;
      outbound: boolean;
    };

async function post(path: string, body: unknown): Promise<Reply> {
  try {
    const response = await studioFetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const reply = (await response.json()) as Reply;
    return { ...reply, ok: response.ok && reply.ok !== false && !reply.error };
  } catch (error) {
    return {
      ok: false,
      error:
        error instanceof Error ? error.message : "The Studio did not answer.",
    };
  }
}

/** Asks the database process. A failure is a reply with `ok: false`, never a throw. */
export const request = (action: Action) => post("/api/request", action);
export const stats = (datasource: string) => post("/api/stats", { datasource });

export function bytes(n: number): string {
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let unit = 0;
  let value = n;
  while (Math.abs(value) >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return unit === 0 ? `${n} B` : `${value.toFixed(1)} ${units[unit]}`;
}
export function duration(seconds: number): string {
  const days = Math.floor(seconds / 86_400);
  const hours = Math.floor((seconds % 86_400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return days
    ? `${days}d ${hours}h`
    : hours
      ? `${hours}h ${minutes}m`
      : `${minutes}m`;
}
export const percent = (ratio: number | null) =>
  ratio === null ? "–" : `${(ratio * 100).toFixed(1)}%`;
export const count = (n: number) => n.toLocaleString("en-US");
/** Change per second between two readings of a counter; null across a reset. */
export function rate(
  now: number,
  before: number,
  seconds: number,
): number | null {
  return seconds > 0 && now >= before ? (now - before) / seconds : null;
}
