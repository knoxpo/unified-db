import { expect, test } from "bun:test";
import {
  actionLimits,
  createActionInspectorStore,
  formatCapturedAction,
  type WorkspaceContext,
} from "./native";
import type { Action } from "./types";

const scope = (): WorkspaceContext => ({
  connection: "default",
  database: "analytics",
  namespace: "public",
});
const bytes = (value: unknown) =>
  new TextEncoder().encode(JSON.stringify(value)).length;

test("capture preserves exact SQL, parameter text, and native wide numbers without inventing browse SQL", () => {
  const query = "SELECT 9007199254740993, '<script>' -- UPDATE\nFROM events;";
  const parameters = '[ {"Int":9007199254740993}, {"Json":null}, "Null" ]';
  expect(
    formatCapturedAction({ action: "sql", query, parameters }),
  ).toMatchObject({
    kind: "sql",
    source: query,
    parameters,
    refresh: false,
  });
  const operation =
    '{ "Put": {"table":"events","row":{"id":{"Int":9007199254740993}}} }';
  expect(formatCapturedAction({ action: "native", operation })).toMatchObject({
    kind: "native",
    source: operation,
    refresh: false,
  });
  const browse: Action = {
    action: "browse",
    table: "events",
    page: 2,
    page_size: 25,
    sort: "id",
    descending: true,
    transaction: "txn-3",
  };
  const formatted = formatCapturedAction(browse);
  expect(formatted.kind).toBe("studio");
  expect(JSON.parse(formatted.source)).toEqual(browse);
  expect(formatted.source).not.toContain("SELECT");
  expect(
    JSON.parse(
      formatCapturedAction({ action: "outcome", id: "receipt" }).source,
    ),
  ).toEqual({ action: "outcome", id: "receipt" });
});

test("request scope and transaction are captured at start independently of later context changes", () => {
  const store = createActionInspectorStore();
  const context = scope();
  const key = store.start(
    { action: "native", operation: '"Catalog"', transaction: "txn-1" },
    context,
    "request-1",
    1234,
  );
  context.database = "another";
  context.namespace = "private";
  expect(store.getSnapshot()[0]).toMatchObject({
    requestId: "request-1",
    transaction: "txn-1",
    startedAt: 1234,
    status: "pending",
    context: scope(),
  });
  store.finish(key, { ok: true }, 23);
  expect(store.getSnapshot()[0]).toMatchObject({
    status: "success",
    elapsedMs: 23,
    context: scope(),
  });
});

test("successful identical read refreshes group only within the same scope and transaction", () => {
  const store = createActionInspectorStore();
  const read: Action = {
    action: "native",
    operation: '"AdminCatalog"',
    transaction: "txn-1",
  };
  for (let i = 0; i < 30; i++) {
    const key = store.start(read, scope(), `read-${i}`);
    store.finish(key, { ok: true }, i);
  }
  expect(store.getSnapshot()).toHaveLength(1);
  expect(store.getSnapshot()[0]).toMatchObject({
    repeats: 30,
    requestId: "read-29",
    elapsedMs: 29,
  });
  for (const context of [
    { ...scope(), database: "other" },
    { ...scope(), namespace: "other" },
    { ...scope(), connection: "other" },
  ]) {
    const key = store.start(
      read,
      context,
      `scope-${context.database}-${context.namespace}-${context.connection}`,
    );
    store.finish(key, { ok: true }, 1);
  }
  const transaction = store.start(
    { ...read, transaction: "txn-2" },
    scope(),
    "other-transaction",
  );
  store.finish(transaction, { ok: true }, 1);
  const failed = store.start(read, scope(), "failed-refresh");
  store.finish(
    failed,
    { ok: false, unknown_outcome: false, error: "Denied" },
    1,
  );
  expect(store.getSnapshot()).toHaveLength(6);
  expect(
    store.getSnapshot().find((entry) => entry.requestId === "read-29")?.repeats,
  ).toBe(30);
  expect(store.getSnapshot()[0].status).toBe("error");
});

test("out-of-order completions retain the newest request and its timing when grouping refreshes", () => {
  const store = createActionInspectorStore();
  const older = store.start({ action: "catalog" }, scope(), "older", 10);
  const newer = store.start({ action: "catalog" }, scope(), "newer", 20);
  store.finish(newer, { ok: true }, 2);
  store.finish(older, { ok: true }, 50);
  expect(store.getSnapshot()).toHaveLength(1);
  expect(store.getSnapshot()[0]).toMatchObject({
    requestId: "newer",
    startedAt: 20,
    elapsedMs: 2,
    repeats: 2,
  });
});

test("refresh traffic cannot evict the latest SQL or user write action", () => {
  const store = createActionInspectorStore();
  const sql = store.start(
    { action: "sql", query: "SELECT 1", parameters: "[]" },
    scope(),
    "old-sql",
  );
  store.finish(sql, { ok: true }, 1);
  const write = store.start(
    { action: "native", operation: '{"Insert":{"table":"events","row":{}}}' },
    scope(),
    "latest-write",
  );
  store.finish(write, { ok: true }, 1);
  for (let i = 0; i < 50; i++) {
    const key = store.start(
      {
        action: "native",
        operation: JSON.stringify({ Scan: { table: `table_${i}` } }),
      },
      scope(),
      `refresh-${i}`,
    );
    store.finish(key, { ok: true }, 1);
  }
  expect(store.getSnapshot()).toHaveLength(actionLimits.entries);
  expect(
    store.getSnapshot().some((entry) => entry.requestId === "latest-write"),
  ).toBe(true);
  expect(
    store.getSnapshot().some((entry) => entry.requestId === "old-sql"),
  ).toBe(false);
  const lastSql = store.start(
    { action: "sql", query: "SELECT 2", parameters: "[]" },
    scope(),
    "latest-sql",
  );
  store.finish(lastSql, { ok: true }, 1);
  for (let i = 0; i < 30; i++)
    store.start({ action: "catalog" }, scope(), `pending-${i}`);
  expect(
    store.getSnapshot().some((entry) => entry.requestId === "latest-sql"),
  ).toBe(true);
  expect(store.getSnapshot().length).toBeLessThanOrEqual(actionLimits.entries);
});

test("UTF-8 request and total retention caps truncate visibly without changing caller payloads", () => {
  const store = createActionInspectorStore();
  const query = `SELECT '${'界😀\\"'.repeat(30_000)}'`;
  const parameters = JSON.stringify([{ Text: "秘密😀".repeat(30_000) }]);
  for (let i = 0; i < 15; i++) {
    const key = store.start(
      { action: "sql", query, parameters },
      scope(),
      `large-${i}`,
    );
    store.finish(
      key,
      { ok: false, error: "錯誤😀".repeat(5000), unknown_outcome: false },
      1,
    );
    expect(bytes(store.getSnapshot())).toBeLessThanOrEqual(
      actionLimits.totalBytes,
    );
    for (const entry of store.getSnapshot()) {
      expect(bytes(entry)).toBeLessThanOrEqual(actionLimits.entryBytes);
      expect(entry.truncated).toBe(true);
      expect(query.startsWith(entry.source)).toBe(true);
      expect(parameters.startsWith(entry.parameters!)).toBe(true);
    }
  }
  expect(query.length).toBeGreaterThan(actionLimits.entryBytes);
  expect(store.getSnapshot()[0].requestId).toBe("large-14");
  expect(store.getSnapshot()[0].source).not.toBe(query);
  store.clear();
  expect(store.getSnapshot()).toEqual([]);
});

test("capture excludes headers, credentials, profiles and response records", () => {
  const store = createActionInspectorStore();
  const action = {
    action: "catalog",
    headers: { Authorization: "Bearer secret-token" },
    profile: { key_file: "/private/client.key", password: "secret-password" },
  } as Action;
  const key = store.start(action, scope(), "safe-request");
  const response = {
    ok: true,
    headers: { cookie: "secret-cookie" },
    data_raw: '{"record":"private-data"}',
  };
  store.finish(key, response, 2);
  const captured = JSON.stringify(store.getSnapshot());
  for (const omitted of [
    "secret-token",
    "secret-password",
    "client.key",
    "secret-cookie",
    "private-data",
    "Authorization",
    "profile",
    "data_raw",
  ])
    expect(captured).not.toContain(omitted);
  expect(store.getSnapshot()[0].source).toBe('{\n  "action": "catalog"\n}');
});

test("statuses distinguish success, known failure and uncertain outcomes without recording response data", () => {
  const store = createActionInspectorStore();
  const outcomes = [
    { result: { ok: true }, status: "success" },
    {
      result: { ok: false, unknown_outcome: false, error: "Denied" },
      status: "error",
    },
    {
      result: { ok: false, unknown_outcome: true, error: "CommitUnknown" },
      status: "unknown",
    },
    {
      result: { ok: false, error: "Transport disconnected" },
      status: "unknown",
    },
  ] as const;
  for (const [index, { result, status }] of outcomes.entries()) {
    const key = store.start(
      { action: "sql", query: "SELECT 1", parameters: "[]" },
      scope(),
      `status-${index}`,
    );
    expect(store.getSnapshot()[0].status).toBe("pending");
    store.finish(key, result, index === 0 ? Number.NaN : 10);
    expect(store.getSnapshot()[0].status).toBe(status);
    expect(store.getSnapshot()[0].elapsedMs).toBe(index === 0 ? 0 : 10);
  }
  store.clear();
  store.finish(1, { ok: true }, 1);
  expect(store.getSnapshot()).toEqual([]);
});
