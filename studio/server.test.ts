import { expect, test } from "bun:test";
import { authorized } from "./server";

test("API requires a session bearer and exact local Host/Origin", () => {
  const origin = "http://127.0.0.1:5555";
  const make = (headers: Record<string, string>) =>
    new Request(`${origin}/api/request`, { method: "POST", headers });
  const headers = {
    host: "127.0.0.1:5555",
    origin,
    authorization: "Bearer private",
  };
  expect(authorized(make(headers), origin, "private")).toBe(true);
  expect(
    authorized(
      make({ ...headers, authorization: "Bearer privaté" }),
      origin,
      "private",
    ),
  ).toBe(false);
  expect(
    authorized(
      make({ ...headers, authorization: "Bearer wrong" }),
      origin,
      "private",
    ),
  ).toBe(false);
  expect(
    authorized(
      make({ ...headers, origin: "https://example.com" }),
      origin,
      "private",
    ),
  ).toBe(false);
  expect(
    authorized(
      make({ ...headers, host: "attacker.example:5555" }),
      origin,
      "private",
    ),
  ).toBe(false);
  expect(
    authorized(make({ host: headers.host, origin }), origin, "private"),
  ).toBe(false);
});

test("HTTP host rejects unauthorized, cross-origin, oversized, and unsupported requests", async () => {
  const { start } = await import("./server");
  const { server, token, dispose } = await start({
    client: "unused",
    bridge: "/usr/bin/false",
    port: 0,
    workingDirectory: import.meta.dir,
  });
  const origin = `http://127.0.0.1:${server.port}`;
  const headers = {
    Authorization: `Bearer ${token}`,
    "Content-Type": "application/json",
    "X-Studio-Session": crypto.randomUUID(),
  };
  try {
    const html = await fetch(origin);
    expect(html.status).toBe(200);
    const document = await html.text();
    expect(document).not.toContain(token);
    const nonce = document.match(
      /name="studio-style-nonce" content="([^"]+)"/,
    )?.[1];
    expect(nonce).toBeTruthy();
    expect(document).toContain(`<meta property="csp-nonce" nonce="${nonce}">`);
    expect(html.headers.get("content-security-policy")).toContain(
      `'nonce-${nonce}'`,
    );
    expect(html.headers.get("content-security-policy")).not.toContain(
      "unsafe-inline",
    );
    expect(html.headers.get("cache-control")).toBe("no-store");
    expect(
      (
        await fetch(`${origin}/api/reconnect`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: "{}",
        })
      ).status,
    ).toBe(403);
    expect(
      (
        await fetch(`${origin}/api/reconnect`, {
          method: "POST",
          headers: { ...headers, Origin: "https://example.com" },
          body: "{}",
        })
      ).status,
    ).toBe(403);
    expect(
      (
        await fetch(`${origin}/api/reconnect`, {
          method: "POST",
          headers: { ...headers, "X-Studio-Session": "monitor" },
          body: "{}",
        })
      ).status,
    ).toBe(400);
    expect(
      (
        await fetch(`${origin}/api/reconnect`, {
          method: "POST",
          headers,
          body: "{}",
        })
      ).status,
    ).toBe(200);
    expect(
      (await fetch(`${origin}/api/request`, { method: "POST" })).status,
    ).toBe(403);
    expect(
      (
        await fetch(`${origin}/api/request`, {
          method: "POST",
          headers: { ...headers, Origin: "https://example.com" },
        })
      ).status,
    ).toBe(403);
    expect((await fetch(`${origin}/api/request`, { headers })).status).toBe(
      405,
    );
    expect(
      (
        await fetch(`${origin}/api/request`, {
          method: "POST",
          headers: { Authorization: headers.Authorization },
        })
      ).status,
    ).toBe(415);
    expect(
      (
        await fetch(`${origin}/api/request`, {
          method: "POST",
          headers,
          body: "x".repeat(16 * 1024 * 1024 + 1),
        })
      ).status,
    ).toBe(413);
    const failure = await fetch(`${origin}/api/request`, {
      method: "POST",
      headers,
      body: "{}",
    });
    expect(failure.status).toBe(502);
    expect((await failure.json()).error).toContain("Reconcile");
  } finally {
    dispose();
  }
});

test("Cookies never authorize: they reach every port on 127.0.0.1", () => {
  const origin = "http://127.0.0.1:5555";
  const request = new Request(`${origin}/api/request`, {
    method: "POST",
    headers: { host: "127.0.0.1:5555", origin, cookie: "token=private" },
  });
  expect(authorized(request, origin, "private")).toBe(false);
});

test("Unlock checks the launch token without setting a cookie", async () => {
  const { start } = await import("./server");
  const { server, token, dispose } = await start({
    client: "unused",
    bridge: "/usr/bin/false",
    port: 0,
    workingDirectory: import.meta.dir,
  });
  const origin = `http://127.0.0.1:${server.port}`;
  const unlock = (headers: Record<string, string>) =>
    fetch(`${origin}/api/unlock`, { method: "POST", headers });
  try {
    expect((await unlock({ Authorization: "Bearer wrong" })).status).toBe(403);
    expect((await unlock({})).status).toBe(403);
    expect(
      (
        await unlock({
          Authorization: `Bearer ${token}`,
          Origin: "https://example.com",
        })
      ).status,
    ).toBe(403);
    expect(
      (
        await fetch(`${origin}/api/unlock`, {
          headers: { Authorization: `Bearer ${token}` },
        })
      ).status,
    ).toBe(405);
    const good = await unlock({ Authorization: `Bearer ${token}` });
    expect(good.status).toBe(200);
    expect(good.headers.get("set-cookie")).toBeNull();
  } finally {
    dispose();
  }
});
