import { expect, test } from "bun:test";
import {
  addConsole,
  closeConsole,
  editConsole,
  fresh,
  MAX_CONSOLES,
  MAX_HISTORY,
  parseState,
  record,
} from "./query-storage";

test("stored state that is missing or malformed starts fresh, never throws", () => {
  for (const text of [
    null,
    "",
    "{",
    "[]",
    '{"consoles":[]}',
    '{"consoles":[{"id":1}]}',
  ]) {
    const state = parseState(text, "SELECT 1;");
    expect(state.consoles.map((c) => c.query)).toEqual(["SELECT 1;"]);
    expect(state.active).toBe(state.consoles[0].id);
  }
  const kept = parseState(
    JSON.stringify({
      consoles: [{ id: "a", title: "mine", query: "SELECT 2;" }],
      active: "gone",
      history: [{ id: "h", query: "x" }, { nope: true }],
    }),
    "SELECT 1;",
  );
  expect(kept.consoles[0].title).toBe("mine");
  expect(kept.active).toBe("a");
  expect(kept.history.length).toBe(1);
});

test("consoles are bounded, and closing always leaves one to type in", () => {
  let state = fresh("a");
  for (let i = 0; i < 20; i++) state = addConsole(state, `q${i}`);
  expect(state.consoles.length).toBe(MAX_CONSOLES);
  state = editConsole(state, { title: "last" });
  expect(state.consoles.at(-1)!.title).toBe("last");
  const closing = state.active;
  state = closeConsole(state, closing);
  expect(state.consoles.some((c) => c.id === closing)).toBe(false);
  expect(state.consoles.some((c) => c.id === state.active)).toBe(true);
  while (state.consoles.length > 1) state = closeConsole(state, state.active);
  state = closeConsole(state, state.active);
  expect(state.consoles.map((c) => c.query)).toEqual([""]);
});

test("history is newest first and drops the oldest past the limit", () => {
  let state = fresh("");
  for (let i = 0; i < MAX_HISTORY + 5; i++)
    state = record(state, {
      query: `q${i}`,
      status: "ok",
      executed_at: i,
      elapsed_ms: 1,
    });
  expect(state.history.length).toBe(MAX_HISTORY);
  expect(state.history[0].query).toBe(`q${MAX_HISTORY + 4}`);
  expect(state.history.at(-1)!.query).toBe("q5");
});
