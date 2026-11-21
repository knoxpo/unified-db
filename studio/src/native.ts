import { isLosslessNumber, parse, stringify } from "lossless-json";
import { isHosted, studioFetch } from "./hosted-auth";
import type { Action, Result } from "./types";
import type { Cell } from "./types";

export function recordValues(
  result: Result,
  cells: Cell[],
): Record<string, unknown> {
  const index = result.rows?.indexOf(cells) ?? -1;
  const values = cells.some((cell) => cell.deferred)
    ? nativeData(result)?.rows?.[index]
    : undefined;
  return Object.fromEntries(
    (result.columns ?? []).map((name, i) => {
      if (cells[i].deferred) {
        if (!values || values[i] === undefined)
          throw Error("Reload this record before editing its files.");
        return [name, values[i]];
      }
      return [name, parse(cells[i].raw)];
    }),
  );
}

// Deliberately per document: duplicated tabs never inherit transaction ownership.
export const tabSession = crypto.randomUUID();
export type WorkspaceContext = {
  connection: string;
  database: string;
  namespace: string;
};
const contextStorage = "unified-studio.workspace.v1";
export function validWorkspaceContext(
  value: unknown,
): value is WorkspaceContext {
  const c = value as WorkspaceContext | null;
  return (
    !!c &&
    (c.connection === "default" ||
      /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i.test(
        c.connection,
      )) &&
    /^[a-z0-9_-]{1,63}$/.test(c.database) &&
    /^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(c.namespace)
  );
}
let workspace: WorkspaceContext = {
  connection: "default",
  database: "default",
  namespace: "public",
};
try {
  const saved = isHosted
    ? null
    : JSON.parse(localStorage.getItem(contextStorage) ?? "null");
  if (validWorkspaceContext(saved)) workspace = saved;
} catch {
  /* Context remains usable when browser storage is unavailable. */
}
export function getWorkspaceContext(): WorkspaceContext {
  return { ...workspace };
}
export function setWorkspaceContext(context: WorkspaceContext): void {
  if (!validWorkspaceContext(context))
    throw Error("Invalid workspace context.");
  workspace = { ...context };
  try {
    if (!isHosted)
      localStorage.setItem(contextStorage, JSON.stringify(workspace));
  } catch {
    /* Context stays selected for this document. */
  }
}
export function workspaceHeaders(): Record<string, string> {
  return {
    "X-Studio-Connection": workspace.connection,
    "X-Studio-Database": workspace.database,
    "X-Studio-Namespace": workspace.namespace,
    "X-Studio-Session": tabSession,
  };
}
export async function connectionProfiles(body: unknown): Promise<any> {
  const response = await studioFetch("/api/connections", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Authorization: `Bearer ${location.hash.slice(1)}`,
    },
    body: JSON.stringify({
      request_id: crypto.randomUUID(),
      ...(body as object),
    }),
  });
  const result = await response.json();
  if (!response.ok || !result.ok)
    throw Error(result.error || "Connection management failed.");
  if (isHosted && ["save", "remove"].includes((body as any)?.action))
    window.dispatchEvent(new Event("studio-connections-changed"));
  return result;
}
export async function reconnectSession(): Promise<void> {
  const response = await studioFetch("/api/reconnect", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Authorization: `Bearer ${location.hash.slice(1)}`,
      ...workspaceHeaders(),
    },
    body: "{}",
  });
  const result = await response.json();
  if (!response.ok || !result.ok)
    throw Error(result.error || "Reconnect failed.");
}
export async function request(
  action: Action,
  id = crypto.randomUUID(),
): Promise<Result> {
  const context = getWorkspaceContext();
  const headers = workspaceHeaders();
  const startedAt = Date.now();
  const captured = actionInspector.start(action, context, id, startedAt);
  try {
    const body = JSON.stringify({ request_id: id, ...action });
    if (new TextEncoder().encode(body).length > 16 * 1024 * 1024 - 4096)
      throw Error(
        "Encoded request exceeds 16 MiB. Upload fewer files per transaction.",
      );
    const cancel =
      action.action === "native" && action.operation === '"Cancel"';
    const response = await studioFetch(
      cancel ? "/api/cancel" : "/api/request",
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${location.hash.slice(1)}`,
          ...headers,
        },
        body,
      },
    );
    const result = await response.json();
    if (!response.ok)
      throw new Error(result.error || `HTTP ${response.status}`);
    actionInspector.finish(captured, result, Date.now() - startedAt);
    return result;
  } catch (error) {
    const result: Result = {
      ok: false,
      error: `${error instanceof Error ? error.message : "Connection failed"} Keep request ${id}; reconcile before retrying a write.`,
      request_id: id,
      elapsed_ms: 0,
      kind: "Error",
    };
    actionInspector.finish(captured, result, Date.now() - startedAt);
    return result;
  }
}
export const encodeNative = (value: unknown): string =>
  stringify(value) ?? "null";
export class NativeRequestError extends Error {
  constructor(result: Result) {
    const message = result.error || "Request failed";
    super(
      message.includes(result.request_id)
        ? message
        : `${message} · Request ${result.request_id}`,
    );
    this.code = result.error_code;
    this.unknown = result.unknown_outcome !== false;
  }
  readonly code?: string;
  readonly unknown: boolean;
}
export function nativeData(result: Result): any {
  if (!result.ok) throw new NativeRequestError(result);
  if (result.data_raw === undefined)
    throw new Error(
      "Incompatible Studio bridge: native response missing. Restart Studio with its matching binary.",
    );
  const data: any = parse(result.data_raw);
  return data;
}
export async function nativeRequest(
  operation: unknown | string,
  transaction?: string,
): Promise<any> {
  return nativeData(
    await request({
      action: "native",
      operation:
        typeof operation === "string" &&
        (operation.startsWith("{") || operation.startsWith('"'))
          ? operation
          : encodeNative(operation),
      transaction,
    }),
  );
}
export function resourceNumbers(value: any): any {
  if (isLosslessNumber(value)) return value.toString();
  if (Array.isArray(value)) return value.map(resourceNumbers);
  if (value && typeof value === "object")
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [
        key,
        key === "cpu_percent" && item != null
          ? Number(String(item))
          : resourceNumbers(item),
      ]),
    );
  return value;
}

export type CapturedAction = {
  kind: "sql" | "native" | "studio";
  label: string;
  source: string;
  parameters?: string;
  refresh: boolean;
};
export type InspectedAction = CapturedAction & {
  key: number;
  requestId: string;
  context: WorkspaceContext;
  transaction?: string;
  startedAt: number;
  elapsedMs: number;
  status: "pending" | "success" | "error" | "unknown";
  error?: string;
  repeats: number;
  truncated: boolean;
};
export const actionLimits = {
  entries: 20,
  entryBytes: 64 * 1024,
  totalBytes: 256 * 1024,
};
const readOperations = new Set([
  "Catalog",
  "AdminCatalog",
  "NamespaceList",
  "DatabaseList",
  "Capabilities",
  "Telemetry",
  "Status",
  "Metrics",
  "Get",
  "Scan",
  "Range",
  "Ttl",
  "GraphCatalog",
  "GraphExplore",
  "Traverse",
  "Search",
  "SearchRequest",
  "SearchSuggest",
  "EffectiveAccess",
  "CheckPolicy",
  "PreviewMigration",
  "PreviewNamespaceChange",
  "PreviewDatabaseChange",
  "Outcome",
  "DatabaseOutcome",
]);
/** Capture only the public action payload, never transport headers or connection profiles. */
export function formatCapturedAction(action: Action): CapturedAction {
  if (action.action === "sql")
    return {
      kind: "sql",
      label: "SQL query",
      source: action.query,
      parameters: action.parameters,
      refresh: false,
    };
  if (action.action === "native") {
    const name =
      action.operation.match(/^\s*(?:\{\s*)?"([^"\\]+)"/)?.[1] ?? "operation";
    return {
      kind: "native",
      label: `Native · ${name}`,
      source: action.operation,
      refresh: readOperations.has(name),
    };
  }
  const payload =
    action.action === "browse"
      ? {
          action: action.action,
          table: action.table,
          page: action.page,
          page_size: action.page_size,
          sort: action.sort,
          descending: action.descending,
          transaction: action.transaction,
        }
      : action.action === "outcome"
        ? { action: action.action, id: action.id }
        : { action: "catalog" };
  return {
    kind: "studio",
    label:
      action.action === "browse"
        ? `Browse · ${action.table}`
        : action.action === "outcome"
          ? "Receipt lookup"
          : "Catalog",
    source: JSON.stringify(payload, null, 2),
    refresh: true,
  };
}
const utf8 = new TextEncoder();
const byteLength = (value: unknown) =>
  utf8.encode(JSON.stringify(value)).length;
function boundedText(text: string, bytes: number): string {
  if (
    utf8.encode(text.slice(0, bytes + 1)).length <= bytes &&
    text.length <= bytes
  )
    return text;
  let low = 0,
    high = Math.min(text.length, bytes);
  while (low < high) {
    const mid = Math.ceil((low + high) / 2);
    if (utf8.encode(text.slice(0, mid)).length <= bytes) low = mid;
    else high = mid - 1;
  }
  if (
    low > 0 &&
    /[\uD800-\uDBFF]/.test(text[low - 1]) &&
    /[\uDC00-\uDFFF]/.test(text[low] ?? "")
  )
    low--;
  return text.slice(0, low);
}
function boundEntry(entry: InspectedAction): InspectedAction {
  const next = { ...entry, context: { ...entry.context } };
  for (const field of ["connection", "database", "namespace"] as const) {
    const value = next.context[field];
    next.context[field] = boundedText(value, 512);
    if (next.context[field] !== value) next.truncated = true;
  }
  // Fixed metadata is bounded too, including caller-supplied request IDs.
  for (const field of ["requestId", "label", "transaction", "error"] as const) {
    const value = next[field];
    if (value !== undefined) {
      const limited = boundedText(value, field === "error" ? 4096 : 512);
      next[field] = limited;
      if (limited !== value) next.truncated = true;
    }
  }
  for (const field of ["source", "parameters"] as const) {
    const value = next[field];
    if (value !== undefined) {
      const limited = boundedText(value, actionLimits.entryBytes / 2);
      next[field] = limited;
      if (limited !== value) next.truncated = true;
    }
  }
  while (byteLength(next) > actionLimits.entryBytes) {
    const field =
      next.source.length >= (next.parameters?.length ?? 0)
        ? "source"
        : "parameters";
    next[field] = (next[field] ?? "").slice(
      0,
      Math.floor((next[field]?.length ?? 0) * 0.8),
    );
    next.truncated = true;
  }
  return next;
}
/** Independent in-memory store, exported so invariants can be tested without rendering React. */
export function createActionInspectorStore() {
  let entries: readonly InspectedAction[] = [];
  let sequence = 0;
  const listeners = new Set<() => void>();
  function publish(next: InspectedAction[]) {
    const pinned = next.find((entry) => !entry.refresh)?.key;
    while (
      next.length > actionLimits.entries ||
      byteLength(next) > actionLimits.totalBytes
    ) {
      let remove = next.length - 1;
      while (remove >= 0 && next[remove].key === pinned) remove--;
      if (remove < 0) break;
      next.splice(remove, 1);
    }
    entries = next;
    for (const listener of listeners) {
      try {
        listener();
      } catch {
        /* Inspection must never interrupt transport. */
      }
    }
  }
  return {
    getSnapshot: () => entries,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    clear() {
      publish([]);
    },
    start(
      action: Action,
      context: WorkspaceContext,
      requestId: string,
      startedAt = Date.now(),
    ) {
      const key = ++sequence;
      const entry = boundEntry({
        ...formatCapturedAction(action),
        key,
        requestId,
        context: { ...context },
        transaction: "transaction" in action ? action.transaction : undefined,
        startedAt,
        elapsedMs: 0,
        status: "pending",
        repeats: 1,
        truncated: false,
      });
      publish([entry, ...entries]);
      return key;
    },
    finish(
      key: number,
      result: Pick<Result, "ok" | "error" | "unknown_outcome">,
      elapsedMs: number,
    ) {
      const old = entries.find((entry) => entry.key === key);
      if (!old) return;
      let entry = boundEntry({
        ...old,
        status: result.ok
          ? "success"
          : result.unknown_outcome === false
            ? "error"
            : "unknown",
        elapsedMs: Math.max(0, Number.isFinite(elapsedMs) ? elapsedMs : 0),
        error: result.ok ? undefined : result.error,
      });
      let rest = entries.filter((item) => item.key !== key);
      if (entry.refresh && entry.status === "success" && !entry.truncated) {
        const same = (item: InspectedAction) =>
          item.refresh &&
          item.status === "success" &&
          !item.truncated &&
          item.kind === entry.kind &&
          item.source === entry.source &&
          item.transaction === entry.transaction &&
          item.context.connection === entry.context.connection &&
          item.context.database === entry.context.database &&
          item.context.namespace === entry.context.namespace;
        const previous = rest.filter(same);
        const latest = previous.reduce(
          (latest, item) => (item.key > latest.key ? item : latest),
          entry,
        );
        entry = {
          ...latest,
          repeats: Math.min(
            Number.MAX_SAFE_INTEGER,
            1 + previous.reduce((sum, item) => sum + item.repeats, 0),
          ),
        };
        rest = rest.filter((item) => !same(item));
      }
      // Preserve request-start ordering when concurrent responses finish out of order.
      publish([boundEntry(entry), ...rest].sort((a, b) => b.key - a.key));
    },
  };
}
export const actionInspector = createActionInspectorStore();
