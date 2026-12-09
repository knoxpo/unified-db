/** The consoles and query history of one datasource, kept in this browser. */
export type SavedConsole = { id: string; title: string; query: string };
export type HistoryEntry = {
  id: string;
  query: string;
  status: "ok" | "error";
  executed_at: number;
  elapsed_ms: number;
  error?: string;
};
export type QueryState = {
  consoles: SavedConsole[];
  active: string;
  history: HistoryEntry[];
};

export const MAX_CONSOLES = 12;
export const MAX_HISTORY = 50;
const MAX_QUERY = 100_000;
const key = (source: string) => `unified-studio.queries.${source}`;
const id = () => crypto.randomUUID();

export const fresh = (query: string): QueryState => {
  const first = { id: id(), title: "", query };
  return { consoles: [first], active: first.id, history: [] };
};

/** What was stored, or a fresh state when it is missing or not in this shape. */
export function parseState(text: string | null, example: string): QueryState {
  try {
    const saved = JSON.parse(text ?? "") as QueryState;
    const consoles = saved.consoles
      .filter(
        (c) =>
          typeof c.id === "string" &&
          typeof c.title === "string" &&
          typeof c.query === "string",
      )
      .slice(0, MAX_CONSOLES);
    if (!consoles.length) return fresh(example);
    return {
      consoles,
      active: consoles.some((c) => c.id === saved.active)
        ? saved.active
        : consoles[0].id,
      history: (Array.isArray(saved.history) ? saved.history : [])
        .filter((e) => typeof e.query === "string" && typeof e.id === "string")
        .slice(0, MAX_HISTORY),
    };
  } catch {
    return fresh(example);
  }
}

export function loadState(source: string, example: string): QueryState {
  try {
    return parseState(localStorage.getItem(key(source)), example);
  } catch {
    return fresh(example);
  }
}
export function saveState(source: string, state: QueryState) {
  try {
    localStorage.setItem(key(source), JSON.stringify(state));
  } catch {
    /* Storage blocked or full: the consoles last for this page only. */
  }
}

export function addConsole(state: QueryState, query: string): QueryState {
  if (state.consoles.length >= MAX_CONSOLES) return state;
  const next = { id: id(), title: "", query };
  return { ...state, consoles: [...state.consoles, next], active: next.id };
}
/** Closes a console. The last one is emptied instead: there is always one to type in. */
export function closeConsole(state: QueryState, closing: string): QueryState {
  if (state.consoles.length === 1)
    return {
      ...state,
      consoles: [{ ...state.consoles[0], title: "", query: "" }],
    };
  const at = state.consoles.findIndex((c) => c.id === closing);
  const consoles = state.consoles.filter((c) => c.id !== closing);
  return {
    ...state,
    consoles,
    active:
      state.active === closing
        ? consoles[Math.min(at, consoles.length - 1)].id
        : state.active,
  };
}
export function editConsole(
  state: QueryState,
  change: Partial<Pick<SavedConsole, "title" | "query">>,
): QueryState {
  return {
    ...state,
    consoles: state.consoles.map((c) =>
      c.id === state.active ? { ...c, ...change } : c,
    ),
  };
}
/** Puts a run at the head of the history; the oldest beyond the limit drop off. */
export function record(
  state: QueryState,
  entry: Omit<HistoryEntry, "id">,
): QueryState {
  return {
    ...state,
    history: [
      { ...entry, id: id(), query: entry.query.slice(0, MAX_QUERY) },
      ...state.history,
    ].slice(0, MAX_HISTORY),
  };
}
