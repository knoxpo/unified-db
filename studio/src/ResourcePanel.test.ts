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
