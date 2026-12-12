import { afterAll, expect, test } from "bun:test";
import { chmodSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Bridge, MAX_QUEUED } from "./bridge";
import { banner, authorized, start } from "./server";

// A stand-in for `udb _studio-session`: answers each line with what it was asked. A request
// whose action is "die" ends it without an answer; "hang" never answers.
const fake = join(mkdtempSync(join(tmpdir(), "studio-test-")), "bridge.ts");
writeFileSync(
  fake,
  `#!/usr/bin/env bun
for await (const line of console) {
  const request = JSON.parse(line);
  if (request.action === "die") process.exit(3);
  if (request.action === "hang") await new Promise(() => {});
  console.log(JSON.stringify({ ok: true, request_id: request.request_id, echo: request, pid: process.pid }));
}
`,
);
chmodSync(fake, 0o755);

const studio = await start({ bridge: [fake], port: 0 });
afterAll(() => studio.dispose());
const origin = `http://127.0.0.1:${studio.server.port}`;
const post = (
  path: string,
  body: unknown,
  headers: Record<string, string> = {},
) =>
  fetch(origin + path, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Origin: origin,
      ...headers,
    },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });

test("only this Studio's page may ask: its host and its origin are both checked", async () => {
  const request = (headers: Record<string, string>) =>
    new Request(origin + "/api/request", { headers });
  const host = new URL(origin).host;
  expect(authorized(request({ host, origin }), origin)).toBe(true);
  // Another site's page states its own origin; a form or image from it states none here.
  for (const headers of [
    { host, origin: "http://evil.example" },
    { host, origin: "null" },
    { host, origin: origin.replace("127.0.0.1", "localhost") },
    { host },
    // A name rebound to this address still sends its own name as the host.
    { host: "evil.example", origin },
    { host: "evil.example", origin: "http://evil.example" },
  ] as Record<string, string>[])
    expect(authorized(request(headers), origin)).toBe(false);

  for (const headers of [{ Origin: "http://evil.example" }, { Origin: "null" }])
    expect(
      (await post("/api/request", { action: "sources" }, headers)).status,
    ).toBe(403);
  // No origin at all: not a page of this Studio.
  expect(
    (
      await fetch(origin + "/api/request", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "sources" }),
      })
    ).status,
  ).toBe(403);
  expect((await post("/api/request", { action: "sources" })).status).toBe(200);
  expect((await fetch(origin + "/api/request")).status).toBe(405);
  const page = await fetch(origin + "/");
  expect(page.status).toBe(200);
  expect(page.headers.get("content-security-policy")).toContain(
    "default-src 'self'",
  );
  // No reply lets another origin read it.
  expect(page.headers.has("access-control-allow-origin")).toBe(false);
});

test("requests reach the database process with a fresh id, and only known actions do", async () => {
  const reply = await (
    await post("/api/request", {
      action: "browse",
      datasource: "store",
      table: "orders",
      request_id: "mine",
    })
  ).json();
  expect(reply.echo.action).toBe("browse");
  expect(reply.echo.table).toBe("orders");
  expect(reply.echo.request_id).not.toBe("mine");
  expect(reply.request_id).toBe(reply.echo.request_id);
  for (const body of [
    { action: "stats", datasource: "store" },
    { action: "_serve" },
    {},
    [1],
    "not json",
  ])
    expect((await post("/api/request", body)).status).toBe(400);
  expect(
    (
      await post(
        "/api/request",
        { action: "sources" },
        { "Content-Type": "text/plain" },
      )
    ).status,
  ).toBe(415);
  expect((await post("/api/nothing", {})).status).toBe(400);
});

test("statistics come from their own process and are shared for two seconds", async () => {
  const first = await (
    await post("/api/stats", { datasource: "store" })
  ).json();
  const again = await (
    await post("/api/stats", { datasource: "store" })
  ).json();
  const other = await (
    await post("/api/stats", { datasource: "tasks" })
  ).json();
  const request = await (
    await post("/api/request", { action: "sources" })
  ).json();
  expect(first.echo).toMatchObject({ action: "stats", datasource: "store" });
  expect(again.request_id).toBe(first.request_id);
  expect(other.request_id).not.toBe(first.request_id);
  expect(other.pid).toBe(first.pid);
  expect(request.pid).not.toBe(first.pid);
});

test("a process that dies fails its request and is replaced; a full queue refuses", async () => {
  const bridge = new Bridge([fake]);
  const before = JSON.parse(
    await bridge.request({ request_id: "a", action: "x" }),
  );
  await expect(
    bridge.request({ request_id: "b", action: "die" }),
  ).rejects.toThrow("stopped before answering");
  const after = JSON.parse(
    await bridge.request({ request_id: "c", action: "x" }),
  );
  expect(after.request_id).toBe("c");
  expect(after.pid).not.toBe(before.pid);

  const waiting = Array.from({ length: MAX_QUEUED }, (_, i) =>
    bridge.request({ request_id: String(i), action: "x" }),
  );
  await expect(
    bridge.request({ request_id: "over", action: "x" }),
  ).rejects.toThrow("busy");
  const answers = (await Promise.all(waiting)).map(
    (line) => JSON.parse(line).request_id,
  );
  expect(answers).toEqual(waiting.map((_, i) => String(i)));
  bridge.dispose();

  // A request that never answers is stopped, and the next one gets a new process.
  const slow = new Bridge([fake], 300);
  await expect(
    slow.request({ request_id: "h", action: "hang" }),
  ).rejects.toThrow();
  expect(
    JSON.parse(await slow.request({ request_id: "n", action: "x" })).request_id,
  ).toBe("n");
  slow.dispose();
});

test("only the diagram frame allows inline styles, and it can do nothing else", async () => {
  const frame = await fetch(origin + "/diagram-frame.html");
  expect(frame.status).toBe(200);
  const policy = frame.headers.get("content-security-policy")!;
  expect(policy).toContain("default-src 'none'");
  expect(policy).toContain("script-src 'self'");
  expect(policy).toContain("frame-ancestors 'self'");
  // No network, no eval, no inline script: a drawing cannot reach the API.
  expect(policy).not.toMatch(
    /connect-src|unsafe-eval|script-src[^;]*unsafe-inline/,
  );
  const page = (await fetch(origin + "/")).headers.get(
    "content-security-policy",
  )!;
  expect(page).not.toContain("unsafe-inline");
  expect(page).toContain("frame-ancestors 'none'");
});

test("the start message names the address and each datasource, and prints names as data", () => {
  const started = {
    url: "http://127.0.0.1:5555/",
    schema: "schema.udb",
    sources: [
      { name: "store", provider: "postgresql", configured: true, url_env: "A" },
      {
        name: "ta\x1b[2Jsks",
        provider: "redis",
        configured: false,
        url_env: "TASKS_URL",
      },
    ],
  };
  const text = banner({ ...started, color: false });
  expect(text).toContain("Open        http://127.0.0.1:5555/");
  expect(text).toContain("Datasources store      PostgreSQL  ready");
  expect(text).toContain("TASKS_URL is not set");
  // No escape sequence without colour, and none from a schema's name with it.
  expect(text).not.toContain("\x1b");
  expect(banner({ ...started, color: true })).not.toContain("\x1b[2J");
  expect(text).toContain("any program on this machine can use it");
});
