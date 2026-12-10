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

const studio = await start({ bridge: [fake], port: 0, token: true });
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
      Authorization: `Bearer ${studio.token}`,
      ...headers,
    },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });

test("only this launch's page may ask: host, origin and token are all checked", async () => {
  const request = (headers: Record<string, string>) =>
    new Request(origin + "/api/request", { headers });
  const host = new URL(origin).host;
  const bearer = `Bearer ${studio.token}`;
  expect(
    authorized(request({ host, authorization: bearer }), origin, studio.token),
  ).toBe(true);
  expect(
    authorized(
      request({ host, authorization: bearer, origin }),
      origin,
      studio.token,
    ),
  ).toBe(true);
  expect(
    authorized(
      request({ host, authorization: bearer, origin: "http://evil.example" }),
      origin,
      studio.token,
    ),
  ).toBe(false);
  expect(
    authorized(
      request({ host: "evil.example", authorization: bearer }),
      origin,
      studio.token,
    ),
  ).toBe(false);
  expect(
    authorized(
      request({ host, authorization: "Bearer " + "0".repeat(64) }),
      origin,
      studio.token,
    ),
  ).toBe(false);
  expect(authorized(request({ host }), origin, studio.token)).toBe(false);

  expect(
    (
      await post(
        "/api/request",
        { action: "sources" },
        { Authorization: "Bearer wrong" },
      )
    ).status,
  ).toBe(403);
  expect((await post("/api/unlock", {})).status).toBe(200);
  expect((await fetch(origin + "/api/request")).status).toBe(405);
  const page = await fetch(origin + "/");
  expect(page.status).toBe(200);
  expect(page.headers.get("content-security-policy")).toContain(
    "default-src 'self'",
  );
  // The token is in the printed URL only, never in a page.
  expect(await page.text()).not.toContain(studio.token);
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
  // No network, no eval, no inline script: a drawing cannot reach the token or the API.
  expect(policy).not.toMatch(
    /connect-src|unsafe-eval|script-src[^;]*unsafe-inline/,
  );
  const page = (await fetch(origin + "/")).headers.get(
    "content-security-policy",
  )!;
  expect(page).not.toContain("unsafe-inline");
  expect(page).toContain("frame-ancestors 'none'");
});

test("a plain address still needs the launch secret, which the first page load alone is handed", async () => {
  const open = await start({ bridge: [fake], port: 0 });
  try {
    const here = `http://127.0.0.1:${open.server.port}`;
    const ask = (headers: Record<string, string>) =>
      fetch(here + "/api/request", {
        method: "POST",
        headers: { "Content-Type": "application/json", ...headers },
        body: JSON.stringify({ action: "sources" }),
      }).then((response) => response.status);
    // The right origin is not enough: any program on the machine can write that header.
    for (const headers of [
      {},
      { Origin: here },
      { Origin: here, Authorization: "Bearer " },
      { Origin: here, Authorization: "Bearer anything" },
    ] as Record<string, string>[])
      expect(await ask(headers)).toBe(403);
    const handed = (html: string) =>
      /<meta name="studio-launch" content="([0-9a-f]{64})">/.exec(html)?.[1];
    // An asset is not the page: it claims nothing.
    await fetch(here + "/diagram-frame.html");
    // Nor is a request another site can cause: an image, a frame, a fetch, a link from it.
    const load = (site: string, mode = "navigate", dest = "document") =>
      fetch(here + "/", {
        headers: {
          "Sec-Fetch-Site": site,
          "Sec-Fetch-Mode": mode,
          "Sec-Fetch-Dest": dest,
        },
      }).then((response) => response.text());
    for (const text of [
      await (await fetch(here + "/")).text(),
      await load("cross-site", "no-cors", "image"),
      await load("cross-site", "navigate", "iframe"),
      await load("cross-site"),
      await load("same-site"),
      await load("none", "cors", "empty"),
    ])
      expect(handed(text)).toBeUndefined();
    // A person opening the address does, once.
    const secret = handed(await load("none"));
    expect(secret).toBe(open.token);
    // Whoever loads the page next, a second browser or another program, is handed nothing.
    expect(handed(await load("none"))).toBeUndefined();
    expect(await ask({ Origin: here, Authorization: `Bearer ${secret}` })).toBe(
      200,
    );
    expect(
      await ask({
        Origin: "http://evil.example",
        Authorization: `Bearer ${secret}`,
      }),
    ).toBe(403);
  } finally {
    open.dispose();
  }
  // With --token the secret is in the printed address and no page carries it.
  expect(await (await fetch(origin + "/")).text()).not.toContain(
    "studio-launch",
  );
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
    token: false,
  };
  const text = banner({ ...started, color: false });
  expect(text).toContain("Open        http://127.0.0.1:5555/");
  expect(text).toContain("Datasources store      PostgreSQL  ready");
  expect(text).toContain("TASKS_URL is not set");
  // No escape sequence without colour, and none from a schema's name with it.
  expect(text).not.toContain("\x1b");
  expect(banner({ ...started, color: true })).not.toContain("\x1b[2J");
  expect(banner({ ...started, token: true, color: false })).toContain("secret");
  expect(text).toContain("first browser to open the address");
});
