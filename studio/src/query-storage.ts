/** Local SQL text/binds only. Never stores result rows or executes saved queries. */
export const storageKey = "unified-studio.query-state.v1";
const maxBytes = 4 * 1024 * 1024;
const maxHistory = 200;
const maxContexts = 32;
const maxDrafts = 12;
export interface QueryContext {
  connection: string;
  database: string;
  namespace: string;
}
export interface ConsoleDraft {
  id: string;
  title: string;
  query: string;
  parameters: string;
  updated_at: number;
}
export interface QueryHistoryEntry {
  id: string;
  context: QueryContext;
  query: string;
  parameters: string;
  request_id: string;
  executed_at: number;
  elapsed_ms: number;
  status: "success" | "error" | "unknown";
  error?: string;
}
export interface QueryState {
  version: 1;
  drafts: Record<string, ConsoleDraft[]>;
  active: Record<string, string>;
  history: QueryHistoryEntry[];
}
export interface QueryStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

function invalid(message: string): never {
  throw Error(`Invalid saved query state: ${message}`);
}
function object(value: unknown, label: string): Record<string, unknown> {
  if (
    !value ||
    typeof value !== "object" ||
    Array.isArray(value) ||
    (Object.getPrototypeOf(value) !== Object.prototype &&
      Object.getPrototypeOf(value) !== null)
  )
    invalid(`${label} must be an object.`);
  return value as Record<string, unknown>;
}
function keys(
  value: Record<string, unknown>,
  required: string[],
  optional: string[] = [],
): void {
  if (
    required.some((key) => !Object.hasOwn(value, key)) ||
    Object.keys(value).some(
      (key) => !required.includes(key) && !optional.includes(key),
    )
  )
    invalid(
      `Expected only ${[...required, ...optional].join(", ")}. Result rows are never stored.`,
    );
}
function string(value: unknown, label: string): string {
  if (typeof value !== "string") invalid(`${label} must be text.`);
  return value;
}
function id(value: unknown, label: string): string {
  const result = string(value, label);
  if (!result.trim()) invalid(`${label} must not be empty.`);
  return result;
}
function timestamp(value: unknown, label: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0)
    invalid(`${label} must be a nonnegative safe integer timestamp.`);
  return value;
}
function context(value: unknown): QueryContext {
  const input = object(value, "Context");
  keys(input, ["connection", "database", "namespace"]);
  return {
    connection: string(input.connection, "Connection"),
    database: string(input.database, "Database"),
    namespace: string(input.namespace, "Namespace"),
  };
}
export function contextKey(value: QueryContext): string {
  const checked = context(value);
  return JSON.stringify([
    checked.connection,
    checked.database,
    checked.namespace,
  ]);
}
function checkedContextKey(value: string): string {
  let decoded: unknown;
  try {
    decoded = JSON.parse(value);
  } catch {
    invalid("Malformed context key.");
  }
  if (
    !Array.isArray(decoded) ||
    decoded.length !== 3 ||
    decoded.some((value) => typeof value !== "string")
  )
    invalid("Malformed context key.");
  const canonical = contextKey({
    connection: decoded[0],
    database: decoded[1],
    namespace: decoded[2],
  });
  if (canonical !== value)
    invalid(
      "Context key must use the canonical connection/database/namespace encoding.",
    );
  return canonical;
}
export function emptyQueryState(): QueryState {
  return { version: 1, drafts: {}, active: {}, history: [] };
}
function draft(value: unknown): ConsoleDraft {
  const input = object(value, "Draft");
  keys(input, ["id", "title", "query", "parameters", "updated_at"]);
  return {
    id: id(input.id, "Draft ID"),
    title: string(input.title, "Draft title"),
    query: string(input.query, "Draft query"),
    parameters: string(input.parameters, "Draft parameters"),
    updated_at: timestamp(input.updated_at, "Draft updated_at"),
  };
}
function historyEntry(value: unknown): QueryHistoryEntry {
  const input = object(value, "History entry");
  keys(
    input,
    [
      "id",
      "context",
      "query",
      "parameters",
      "request_id",
      "executed_at",
      "elapsed_ms",
      "status",
    ],
    ["error"],
  );
  if (
    input.status !== "success" &&
    input.status !== "error" &&
    input.status !== "unknown"
  )
    invalid("Unknown history status.");
  if (
    typeof input.elapsed_ms !== "number" ||
    !Number.isFinite(input.elapsed_ms) ||
    input.elapsed_ms < 0 ||
    input.elapsed_ms > Number.MAX_SAFE_INTEGER
  )
    invalid("Elapsed time must be a finite nonnegative duration.");
  const result: QueryHistoryEntry = {
    id: id(input.id, "History ID"),
    context: context(input.context),
    query: string(input.query, "History query"),
    parameters: string(input.parameters, "History parameters"),
    request_id: string(input.request_id, "Request ID"),
    executed_at: timestamp(input.executed_at, "History executed_at"),
    elapsed_ms: input.elapsed_ms,
    status: input.status,
  };
  if (Object.hasOwn(input, "error"))
    result.error = string(input.error, "History error");
  return result;
}
function validate(value: unknown): QueryState {
  const input = object(value, "State");
  if (input.version !== 1)
    invalid("Unsupported version; saved data was not changed.");
  keys(input, ["version", "drafts", "active", "history"]);
  const rawDrafts = object(input.drafts, "Draft contexts"),
    rawActive = object(input.active, "Active consoles");
  if (Object.keys(rawDrafts).length > maxContexts)
    invalid("More than 32 draft contexts. Drafts were not discarded.");
  const drafts = Object.fromEntries(
    Object.entries(rawDrafts).map(([key, value]) => {
      checkedContextKey(key);
      if (!Array.isArray(value) || value.length > maxDrafts)
        invalid(
          "A context supports at most 12 drafts. Drafts were not discarded.",
        );
      const entries = value.map(draft);
      if (new Set(entries.map((entry) => entry.id)).size !== entries.length)
        invalid("Duplicate draft IDs within a context.");
      return [key, entries];
    }),
  );
  const active = Object.fromEntries(
    Object.entries(rawActive).map(([key, value]) => {
      checkedContextKey(key);
      const selected = id(value, "Active draft ID");
      if (
        !Object.hasOwn(drafts, key) ||
        !drafts[key].some((entry) => entry.id === selected)
      )
        invalid("Active draft must belong to its own context.");
      return [key, selected];
    }),
  );
  if (!Array.isArray(input.history)) invalid("History must be an array.");
  const history = input.history.map(historyEntry);
  if (new Set(history.map((entry) => entry.id)).size !== history.length)
    invalid("Duplicate history IDs.");
  return { version: 1, drafts, active, history };
}
const byteLength = (value: string) =>
  new TextEncoder().encode(value).byteLength;
function bounded(value: unknown): QueryState {
  const state = validate(value);
  // Stable sort preserves insertion order for equal execution timestamps.
  state.history.sort((a, b) => b.executed_at - a.executed_at);
  state.history = state.history.slice(0, maxHistory);
  const contexts = () =>
    new Set([
      ...Object.keys(state.drafts),
      ...state.history.map((entry) => contextKey(entry.context)),
    ]).size;
  while (contexts() > maxContexts && state.history.length) state.history.pop();
  while (byteLength(JSON.stringify(state)) > maxBytes && state.history.length)
    state.history.pop();
  if (byteLength(JSON.stringify(state)) > maxBytes)
    throw Error(
      "Query drafts exceed the 4 MiB local storage budget. Keep the in-memory drafts and shorten or export them before saving.",
    );
  return state;
}
export function loadQueryState(storage: QueryStorage): QueryState {
  let raw: string | null;
  try {
    raw = storage.getItem(storageKey);
  } catch (cause) {
    throw Error(
      "Query storage could not be read. In-memory queries remain available.",
      { cause },
    );
  }
  if (raw === null) return emptyQueryState();
  if (byteLength(raw) > maxBytes)
    throw Error(
      "Saved query state exceeds the 4 MiB limit. Existing storage was not changed.",
    );
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (cause) {
    throw Error(
      "Saved query state is malformed JSON. Existing storage was not changed.",
      { cause },
    );
  }
  return bounded(parsed);
}
export function saveQueryState(
  storage: QueryStorage,
  state: QueryState,
): QueryState {
  const next = bounded(state);
  try {
    storage.setItem(storageKey, JSON.stringify(next));
  } catch (cause) {
    throw Error(
      "Query history could not be saved: browser storage is full or unavailable. Keep the current in-memory drafts and history.",
      { cause },
    );
  }
  return next;
}
export function appendQueryHistory(
  state: QueryState,
  entry: QueryHistoryEntry,
): QueryState {
  // Validate before trimming, so duplicates/malformed entries cannot disappear unnoticed.
  const checked = validate(state);
  return bounded({
    ...checked,
    history: [historyEntry(entry), ...checked.history],
  });
}
