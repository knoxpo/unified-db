import { describe, expect, test } from "bun:test";
import {
  storageKey,
  contextKey,
  emptyQueryState,
  loadQueryState,
  saveQueryState,
  appendQueryHistory,
  type QueryStorage,
  type QueryState,
  type QueryContext,
  type ConsoleDraft,
  type QueryHistoryEntry,
} from "./query-storage";
const context: QueryContext = {
  connection: "https://db.example:443",
  database: "project",
  namespace: "public",
};
const consoleDraft = (id = "console"): ConsoleDraft => ({
  id,
  title: "New query",
  query: "SELECT $1;",
  parameters: '[{"Int":9007199254740993}]',
  updated_at: 100,
});
const entry = (
  id = "history",
  executed_at = 100,
  scope = context,
): QueryHistoryEntry => ({
  id,
  context: scope,
  query: "SELECT $1;",
  parameters:
    '[{"Decimal":{"coefficient":170141183460469231731687303715884105727,"scale":2}}]',
  request_id: `request-${id}`,
  executed_at,
  elapsed_ms: 1.25,
  status: "success",
});
function storage(initial?: string) {
  const items = new Map<string, string>(
    initial === undefined ? [] : [[storageKey, initial]],
  );
  let writes = 0;
  let removals = 0;
  return {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      writes++;
      items.set(key, value);
    },
    removeItem: (key: string) => {
      removals++;
      items.delete(key);
    },
    get writes() {
      return writes;
    },
    get removals() {
      return removals;
    },
  };
}
function withDraft(scope = context): QueryState {
  const state = emptyQueryState(),
    key = contextKey(scope);
  state.drafts[key] = [consoleDraft()];
  state.active[key] = "console";
  return state;
}

describe("local query state exactness and isolation", () => {
  test("new state is independent and reads never execute or mutate storage", () => {
    const a = emptyQueryState(),
      b = emptyQueryState();
    a.history.push(entry());
    expect(b.history).toHaveLength(0);
    const disk = storage();
    expect(loadQueryState(disk)).toEqual(b);
    expect(disk.writes).toBe(0);
    expect(disk.removals).toBe(0);
  });
  test("context encoding isolates connection, database, namespace and delimiter-like names", () => {
    const contexts = [
      context,
      { ...context, connection: "other" },
      { ...context, database: "other" },
      { ...context, namespace: "other" },
      { connection: "a:b", database: "c", namespace: "" },
      { connection: "a", database: "b:c", namespace: "" },
    ];
    expect(new Set(contexts.map(contextKey)).size).toBe(contexts.length);
    expect(contextKey(context)).toBe(
      '["https://db.example:443","project","public"]',
    );
  });
  test("roundtrip preserves exact SQL, bind text, literals, errors and per-context active consoles", () => {
    const state = withDraft(),
      second = { ...context, namespace: "private" },
      key = contextKey(second);
    state.drafts[key] = [
      {
        ...consoleDraft("console"),
        query: "-- 9007199254740993\nSELECT 'null', $1;",
        parameters: ' [ {"Json":null}, "Null", {"Int":9223372036854775807} ] ',
        title: "Untitled 雪",
      },
    ];
    state.active[key] = "console";
    state.history = [
      {
        ...entry(),
        status: "unknown",
        error: "Transport closed\nrequest id retained",
      },
    ];
    const before = JSON.stringify(state),
      disk = storage();
    expect(saveQueryState(disk, state)).toEqual(state);
    expect(loadQueryState(disk)).toEqual(state);
    expect(JSON.stringify(state)).toBe(before);
    expect(disk.removals).toBe(0);
  });
  test("history can be cleared while preserving drafts and active consoles", () => {
    const state = withDraft(),
      disk = storage();
    state.history = [entry()];
    saveQueryState(disk, state);
    saveQueryState(disk, { ...state, history: [] });
    const next = loadQueryState(disk);
    expect(next.history).toEqual([]);
    expect(next.drafts).toEqual(state.drafts);
    expect(next.active).toEqual(state.active);
    disk.removeItem(storageKey);
    expect(loadQueryState(disk)).toEqual(emptyQueryState());
  });
});

describe("bounded history without draft loss", () => {
  test("keeps latest 200 chronologically, without mutating RAM state", () => {
    const state = withDraft();
    state.history = Array.from({ length: 201 }, (_, n) => entry(`h${n}`, n));
    const disk = storage(),
      next = saveQueryState(disk, state);
    expect(next.history).toHaveLength(200);
    expect(next.history[0].id).toBe("h200");
    expect(next.history.at(-1)!.id).toBe("h1");
    expect(state.history).toHaveLength(201);
    expect(next.drafts).toEqual(state.drafts);
  });
  test("history-only contexts trim oldest to 32 and draft contexts are never discarded", () => {
    const state = emptyQueryState();
    state.history = Array.from({ length: 33 }, (_, n) =>
      entry(`h${n}`, n, { ...context, namespace: `ns${n}` }),
    );
    const next = saveQueryState(storage(), state);
    expect(next.history).toHaveLength(32);
    expect(next.history.some((e) => e.id === "h0")).toBe(false);
    const pinned = emptyQueryState();
    for (let n = 0; n < 32; n++)
      pinned.drafts[contextKey({ ...context, namespace: `draft${n}` })] = [
        consoleDraft(),
      ];
    const added = appendQueryHistory(pinned, entry("outside", 1000));
    expect(Object.keys(added.drafts)).toHaveLength(32);
    expect(added.history).toHaveLength(0);
    pinned.drafts[contextKey({ ...context, namespace: "draft32" })] = [
      consoleDraft(),
    ];
    expect(() => saveQueryState(storage(), pinned)).toThrow(
      "32 draft contexts",
    );
  });
  test("draft count cap rejects all 13 instead of silently dropping one", () => {
    const state = withDraft(),
      key = contextKey(context);
    state.drafts[key] = Array.from({ length: 13 }, (_, n) =>
      consoleDraft(`d${n}`),
    );
    state.active[key] = "d0";
    const disk = storage();
    expect(() => saveQueryState(disk, state)).toThrow("12 drafts");
    expect(state.drafts[key]).toHaveLength(13);
    expect(disk.writes).toBe(0);
  });
  test("UTF-8 byte budget evicts only oldest history, including large entries", () => {
    const state = withDraft();
    state.history = [
      { ...entry("recent", 2), query: "recent" },
      { ...entry("large-old", 1), query: "雪".repeat(1500000) },
    ];
    const disk = storage(),
      next = saveQueryState(disk, state);
    expect(next.history.map((e) => e.id)).toEqual(["recent"]);
    expect(next.drafts).toEqual(state.drafts);
    expect(
      new TextEncoder().encode(disk.getItem(storageKey)!).byteLength,
    ).toBeLessThanOrEqual(4 * 1024 * 1024);
    expect(state.history).toHaveLength(2);
  });
  test("draft-only byte overflow throws before touching prior persisted state", () => {
    const disk = storage(),
      state = withDraft();
    saveQueryState(disk, state);
    const previous = disk.getItem(storageKey);
    state.drafts[contextKey(context)][0].query = "雪".repeat(1500000);
    expect(() => saveQueryState(disk, state)).toThrow(
      "drafts exceed the 4 MiB",
    );
    expect(disk.getItem(storageKey)).toBe(previous);
    expect(state.drafts[contextKey(context)][0].query.length).toBe(1500000);
  });
});

describe("malformed state and storage failures", () => {
  test("unsupported versions and malformed JSON remain untouched for recovery", () => {
    for (const raw of ['{"version":2}', "{", "null", "[]"]) {
      const disk = storage(raw);
      expect(() => loadQueryState(disk)).toThrow();
      expect(disk.getItem(storageKey)).toBe(raw);
      expect(disk.writes).toBe(0);
      expect(disk.removals).toBe(0);
    }
    const tooBig = storage(" ".repeat(4 * 1024 * 1024 + 1));
    expect(() => loadQueryState(tooBig)).toThrow("4 MiB");
  });
  test("rejects unsafe timestamp types, invalid statuses and extra result data", () => {
    for (const bad of [
      "1",
      null,
      -1,
      0.5,
      Number.MAX_SAFE_INTEGER + 1,
      NaN,
      Infinity,
    ]) {
      const state = withDraft();
      (state.drafts[contextKey(context)][0] as any).updated_at = bad;
      expect(() => saveQueryState(storage(), state)).toThrow("timestamp");
    }
    for (const change of [
      { executed_at: "100" },
      { executed_at: 9007199254740992 },
      { elapsed_ms: Infinity },
      { status: "pending" },
      { rows: [{ secret: "data" }] },
    ]) {
      const state = withDraft();
      state.history = [{ ...entry(), ...change } as any];
      expect(() => saveQueryState(storage(), state)).toThrow();
    }
  });
  test("duplicate IDs are rejected before any oldest-history trimming", () => {
    const state = withDraft();
    state.history = Array.from({ length: 201 }, (_, n) => entry(`h${n}`, n));
    state.history[0].id = "h200";
    expect(() => saveQueryState(storage(), state)).toThrow("Duplicate history");
    const state2 = withDraft();
    state2.drafts[contextKey(context)].push(consoleDraft());
    expect(() => saveQueryState(storage(), state2)).toThrow("Duplicate draft");
    expect(() =>
      appendQueryHistory({ ...withDraft(), history: [entry()] }, entry()),
    ).toThrow("Duplicate history");
  });
  test("active draft references cannot cross contexts", () => {
    const state = withDraft(),
      other = contextKey({ ...context, namespace: "other" });
    state.drafts[other] = [consoleDraft("different")];
    state.active[other] = "console";
    expect(() => saveQueryState(storage(), state)).toThrow("own context");
    state.active = { invalid: "console" };
    expect(() => saveQueryState(storage(), state)).toThrow("context key");
  });
  test("quota and denied reads report explicit errors while preserving RAM and old data", () => {
    const state = withDraft(),
      before = JSON.stringify(state);
    const quota: QueryStorage = {
      getItem: () => null,
      setItem: () => {
        throw new DOMException("full", "QuotaExceededError");
      },
      removeItem: () => {
        throw Error("must not remove");
      },
    };
    expect(() => saveQueryState(quota, state)).toThrow(
      "browser storage is full or unavailable",
    );
    expect(JSON.stringify(state)).toBe(before);
    expect(() =>
      loadQueryState({
        ...quota,
        getItem: () => {
          throw Error("access denied");
        },
      }),
    ).toThrow("could not be read");
  });
});
