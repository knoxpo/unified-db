import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ResourcePanel, type ResourceSample } from "./ResourcePanel";

test("Checkpoint is offered only when the host supplies the admin action, and never requested on render", () => {
  const sample: ResourceSample = {
    sampled_unix_ms: 0,
    cpu_percent: null,
    logical_cores: null,
    rss_bytes: null,
    system_total_bytes: null,
    system_available_bytes: null,
    admission_limit_bytes: 0,
    disk_total_bytes: null,
    disk_available_bytes: null,
    database_bytes: null,
    wal_bytes: null,
    checkpoint_bytes: null,
    active_connections: 0,
    max_connections: 1,
    active_transactions: 0,
    collections: [],
    operations: {},
  };
  let requests = 0;
  const render = (onCheckpoint?: () => Promise<unknown>) =>
    renderToStaticMarkup(
      createElement(ResourcePanel, { sample, history: [], onCheckpoint }),
    );
  expect(render()).not.toContain("Checkpoint now");
  expect(render(async () => requests++)).toContain("Checkpoint now");
  expect(requests).toBe(0);
});

const emptySample = (): ResourceSample => ({
  sampled_unix_ms: 0,
  cpu_percent: null,
  logical_cores: null,
  rss_bytes: null,
  system_total_bytes: null,
  system_available_bytes: null,
  admission_limit_bytes: 0,
  disk_total_bytes: null,
  disk_available_bytes: null,
  database_bytes: null,
  wal_bytes: null,
  checkpoint_bytes: null,
  active_connections: 0,
  max_connections: 1,
  active_transactions: 0,
  collections: [],
  operations: {},
});

test("Usage tables are named data tables with every column and exact counters", () => {
  const sample: ResourceSample = {
    ...emptySample(),
    collections: [
      {
        table: "orders",
        storage: "MemoryOnly",
        records: "9007199254740993",
        base_bytes: 1024,
        json_bytes: 0,
        ordered_index_bytes: 0,
        json_index_bytes: 0,
        search_index_bytes: 0,
        adjacency_bytes: 0,
      },
    ],
    operations: {
      sql: { requests: 3, errors: 1, elapsed_micros: 1500 },
      kv: { requests: 2, errors: 0, elapsed_micros: 10 },
    },
  };
  const html = renderToStaticMarkup(
    createElement(ResourcePanel, { sample, history: [] }),
  );
  expect(html).toContain('aria-label="Collection memory composition"');
  expect(html).toContain('aria-label="Operation totals"');
  for (const heading of [
    "Collection",
    "Storage",
    "Records",
    "Base payload",
    "JSON payload",
    "Ordered indexes",
    "JSON indexes",
    "Full-text",
    "Adjacency",
    "Total estimate",
    "Operation family",
    "Requests",
    "Errors",
    "Elapsed time",
  ])
    expect(html).toContain(`>${heading}<`);
  expect(html).toContain("9,007,199,254,740,993");
  expect(html).toContain("Memory only");
  expect(html).toContain("1.5 ms");
  expect(html.indexOf(">kv<")).toBeLessThan(html.indexOf(">sql<"));
  expect(html).not.toContain("No collection estimates available.");
});

test("Empty usage tables say so instead of rendering blank tables", () => {
  const html = renderToStaticMarkup(
    createElement(ResourcePanel, { sample: emptySample(), history: [] }),
  );
  expect(html).toContain("No collection estimates available.");
  expect(html).toContain("No operation totals available.");
  expect(html).not.toContain("<table");
});

test("Backup keeps its named, validated name field and submit button", () => {
  const html = renderToStaticMarkup(
    createElement(ResourcePanel, {
      sample: emptySample(),
      history: [],
      onBackup: async () => {},
      onCheckpoint: async () => {},
    }),
  );
  expect(html).toMatch(
    /<input[^>]*aria-label="Backup name"[^>]*required=""[^>]*maxLength="128"/,
  );
  expect(html).toMatch(/<button[^>]*type="submit"[^>]*>Back up now/);
  expect(html).toMatch(/<button[^>]*type="button"[^>]*>Checkpoint now/);
});
