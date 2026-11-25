import { basename, join, resolve } from "node:path";
import {
  BridgeSessions,
  bridgeContext,
  changedConnection,
  contextKey,
  type BridgeContext,
} from "./bridge";
import { parse } from "lossless-json";
import { parseArgs } from "node:util";
import { randomBytes, timingSafeEqual } from "node:crypto";

const headers = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "Content-Security-Policy":
    "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
};
export function sessionCookie(origin: string): string {
  // Cookies on 127.0.0.1 are shared across ports, so the name carries the port.
  return `studio_session_${new URL(origin).port}`;
}
function same(supplied: string, expected: string): boolean {
  const suppliedBytes = Buffer.from(supplied);
  const expectedBytes = Buffer.from(expected);
  return (
    suppliedBytes.byteLength === expectedBytes.byteLength &&
    timingSafeEqual(suppliedBytes, expectedBytes)
  );
}
export function authorized(
  request: Request,
  origin: string,
  token: string,
): boolean {
  const name = `${sessionCookie(origin)}=`;
  const cookie = (request.headers.get("cookie") ?? "")
    .split(";")
    .map((part) => part.trim())
    .find((part) => part.startsWith(name))
    ?.slice(name.length);
  return (
    request.headers.get("host") === new URL(origin).host &&
    (!request.headers.has("origin") ||
      request.headers.get("origin") === origin) &&
    (same(request.headers.get("authorization") ?? "", `Bearer ${token}`) ||
      (cookie !== undefined && same(cookie, token)))
  );
}

export function requestContext(request: Request): BridgeContext {
  return bridgeContext({
    connection: request.headers.get("X-Studio-Connection") ?? "default",
    database: request.headers.get("X-Studio-Database") ?? "default",
    namespace: request.headers.get("X-Studio-Namespace") ?? "public",
  });
}

type HostedAuth = { sessions: BridgeSessions; scope: string; user: string };
export interface HostedAdapter {
  origin: string;
  authorize(request: Request): Promise<HostedAuth>;
  profiles(request: Request, auth: HostedAuth, body: string): Promise<string>;
  api(
    request: Request,
    pathname: string,
    headers: Record<string, string>,
  ): Promise<Response | undefined>;
}

export async function start(options: {
  client: string;
  bridge: string;
  port: number;
  workingDirectory: string;
  open?: boolean;
  hosted?: HostedAdapter;
}) {
  const build =
    options.hosted && process.env.STUDIO_ASSETS_DIR
      ? null
      : await Bun.build({
          entrypoints: [join(import.meta.dir, "src/index.html")],
          minify: true,
          target: "browser",
        });
  if (build && !build.success)
    throw new Error(build.logs.map(String).join("\n"));
  const assets = new Map<string, Blob>(
    build
      ? build.outputs.map((asset) => [`/${basename(asset.path)}`, asset])
      : [],
  );
  if (!build) {
    for await (const name of new Bun.Glob("*").scan(
      process.env.STUDIO_ASSETS_DIR!,
    )) {
      assets.set(
        `/${name}`,
        Bun.file(join(process.env.STUDIO_ASSETS_DIR!, name)),
      );
    }
  }
  const token = randomBytes(32).toString("hex");
  const styleNonce = randomBytes(16).toString("base64");
  const responseHeaders = {
    ...headers,
    "Content-Security-Policy": headers["Content-Security-Policy"].replace(
      "style-src 'self'",
      `style-src 'self' 'nonce-${styleNonce}'`,
    ),
  };
  const sessions = new BridgeSessions(options);
  const monitors = new Map<
    string,
    { at: number; used: number; connection: string; value: Promise<string> }
  >();
  const reply = (body: unknown, status = 200) =>
    Response.json(body, { status, headers: responseHeaders });
  const server = Bun.serve({
    hostname: options.hosted ? "0.0.0.0" : "127.0.0.1",
    port: options.port,
    maxRequestBodySize: 16 * 1024 * 1024,
    idleTimeout: 255,
    async fetch(request): Promise<Response> {
      const origin: string =
        options.hosted?.origin ?? `http://127.0.0.1:${server.port}`;
      const url = new URL(request.url);
      if (request.headers.get("host") !== new URL(origin).host)
        return reply({ error: "Invalid host" }, 403);
      if (options.hosted) {
        const response = await options.hosted.api(
          request,
          url.pathname,
          responseHeaders,
        );
        if (response) return response;
      }
      if (!options.hosted && url.pathname === "/api/unlock") {
        if (request.method !== "POST") return reply({ error: "Use POST" }, 405);
        if (!authorized(request, origin, token))
          return reply(
            {
              error:
                "That token does not match this Studio launch. Open the URL printed in the Studio terminal.",
            },
            403,
          );
        return Response.json(
          { ok: true },
          {
            headers: {
              ...responseHeaders,
              "Set-Cookie": `${sessionCookie(origin)}=${token}; HttpOnly; SameSite=Strict; Path=/`,
            },
          },
        );
      }
      if (
        url.pathname === "/api/request" ||
        url.pathname === "/api/telemetry" ||
        url.pathname === "/api/cancel" ||
        url.pathname === "/api/reconnect" ||
        url.pathname === "/api/connections"
      ) {
        if (
          options.hosted
            ? request.headers.get("origin") !== origin
            : !authorized(request, origin, token)
        )
          return reply(
            {
              error:
                "This session is locked. Open the URL printed in the Studio terminal.",
            },
            403,
          );
        if (request.method !== "POST") return reply({ error: "Use POST" }, 405);
        if (
          request.headers.get("content-type")?.split(";")[0] !==
          "application/json"
        )
          return reply({ error: "Use application/json" }, 415);
        try {
          const auth = options.hosted
            ? await options.hosted.authorize(request)
            : undefined;
          const activeSessions = auth?.sessions ?? sessions;
          const body = await request.text();
          if (Buffer.byteLength(body) > 16 * 1024 * 1024)
            return reply({ error: "Request exceeds 16 MiB" }, 413);
          let result: string;
          if (url.pathname === "/api/connections") {
            const connection = changedConnection(body);
            try {
              result =
                options.hosted && auth
                  ? await options.hosted.profiles(request, auth, body)
                  : await activeSessions.profiles(body);
            } finally {
              if (connection)
                for (const [key, cached] of monitors)
                  if (cached.connection === connection) monitors.delete(key);
            }
            return new Response(result, {
              headers: {
                ...responseHeaders,
                "Content-Type": "application/json",
              },
            });
          }
          const session = request.headers.get("X-Studio-Session") ?? "";
          if (
            !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
              session,
            )
          )
            return reply({ error: "A browser-tab UUID is required." }, 400);
          let context: BridgeContext;
          try {
            context = requestContext(request);
          } catch (error) {
            return reply(
              {
                error:
                  error instanceof Error
                    ? error.message
                    : "Invalid selected context.",
              },
              400,
            );
          }
          if (url.pathname === "/api/reconnect") {
            for (const key of activeSessions.reconnect(session, context))
              monitors.delete(auth ? `${auth.scope}:${key}` : key);
            return reply({ ok: true });
          }
          if (url.pathname === "/api/cancel") {
            const cancel = parse(body);
            if (
              !cancel ||
              typeof cancel !== "object" ||
              !("action" in cancel) ||
              cancel.action !== "native" ||
              !("operation" in cancel) ||
              cancel.operation !== '"Cancel"' ||
              !("transaction" in cancel) ||
              typeof cancel.transaction !== "string" ||
              !/^\d{1,20}$/.test(cancel.transaction) ||
              !("request_id" in cancel) ||
              typeof cancel.request_id !== "string"
            )
              return reply(
                { error: "Only transaction cancellation is accepted." },
                400,
              );
            result = await activeSessions.monitor(
              JSON.stringify({
                request_id: cancel.request_id,
                action: "native",
                operation: '"Cancel"',
                transaction: cancel.transaction,
              }),
              context,
            );
          } else if (url.pathname === "/api/telemetry") {
            const now = Date.now();
            for (const [key, cached] of monitors)
              if (now - cached.used >= 65_000) monitors.delete(key);
            const key = auth
              ? `${auth.scope}:${contextKey(context)}`
              : contextKey(context);
            let monitor = monitors.get(key);
            if (!monitor || now - monitor.at >= 2000) {
              if (!monitor && monitors.size >= 16)
                return reply(
                  {
                    error:
                      "Studio has 16 active monitoring contexts. Wait for unused contexts to expire.",
                  },
                  429,
                );
              monitor = {
                at: now,
                used: now,
                connection: context.connection,
                value: activeSessions.monitor(
                  JSON.stringify({
                    request_id: crypto.randomUUID(),
                    action: "native",
                    operation: '"Telemetry"',
                  }),
                  context,
                ),
              };
              monitors.set(key, monitor);
            }
            monitor.used = now;
            result = await monitor.value;
          } else {
            result = await activeSessions.request(session, body, context);
          }
          return new Response(result, {
            headers: { ...responseHeaders, "Content-Type": "application/json" },
          });
        } catch (error) {
          const message =
            error instanceof Error ? error.message : "Unknown failure";
          return reply(
            {
              error:
                url.pathname === "/api/connections"
                  ? message
                  : "Connection failed. " +
                    message +
                    " Reconcile the request ID before retrying a write.",
            },
            message.includes("busy") || message.includes("16 active")
              ? 429
              : message.includes("Reconnect before changing") ||
                  message.includes("profile changed")
                ? 409
                : 502,
          );
        }
      }
      if (request.method !== "GET") return reply({ error: "Use GET" }, 405);
      const asset = assets.get(
        url.pathname === "/" ? "/index.html" : url.pathname,
      );
      if (!asset) return reply({ error: "Not found" }, 404);
      const body = asset.type.startsWith("text/html")
        ? (await asset.text()).replace(
            "</head>",
            `<meta name="studio-style-nonce" content="${styleNonce}"><meta property="csp-nonce" nonce="${styleNonce}">${options.hosted ? '<meta name="studio-hosted" content="true">' : ""}</head>`,
          )
        : asset;
      return new Response(body, {
        headers: { ...responseHeaders, "Content-Type": asset.type },
      });
    },
  });
  const url =
    options.hosted?.origin ?? `http://127.0.0.1:${server.port}/#${token}`;
  console.log(
    `\nUnified Studio\n${url}\n\n${options.hosted ? "Hosted login" : "Local session"} · experimental database\nCtrl+C stops Studio; the database stays running.\n`,
  );
  if (options.open) {
    const command =
      process.platform === "darwin"
        ? "open"
        : process.platform === "win32"
          ? "explorer"
          : "xdg-open";
    try {
      Bun.spawn([command, url], { stdout: "ignore", stderr: "ignore" });
    } catch {
      console.log("Open the URL above in your browser.");
    }
  }
  return {
    server,
    token,
    dispose: () => {
      sessions.dispose();
      monitors.clear();
      server.stop(true);
    },
  };
}

if (import.meta.main) {
  const { values } = parseArgs({
    args: Bun.argv.slice(2),
    options: {
      client: { type: "string" },
      bridge: { type: "string" },
      port: { type: "string", default: "5555" },
      "working-directory": { type: "string", default: process.cwd() },
      open: { type: "boolean", default: false },
    },
    strict: true,
  });
  if (!values.client || !values.bridge)
    throw new Error(
      "Launch with unified-db studio or db-admin studio --client CLIENT.json",
    );
  const port = Number(values.port);
  if (!Number.isInteger(port) || port < 0 || port > 65535)
    throw new Error("Invalid web port");
  await start({
    client: resolve(values.client),
    bridge: resolve(values.bridge),
    port,
    workingDirectory: resolve(values["working-directory"]!),
    open: values.open,
  });
}

if (process.env.NODE_ENV === "test") {
  const { test, expect } = await import("bun:test");
  test("HTTP profiles and selected context caches preserve authorization and database isolation", async () => {
    const { mkdtemp, chmod, rm } = await import("node:fs/promises");
    const { tmpdir } = await import("node:os");
    const directory = await mkdtemp(join(tmpdir(), "studio-context-http-"));
    const bridge = join(directory, "bridge");
    await Bun.write(
      bridge,
      `#!${process.execPath}
if (Bun.argv[2] === "_studio-profiles") {
 const request=JSON.parse(await Bun.stdin.text());
 console.log(JSON.stringify({ok:true,request_id:request.request_id,revision:0,connections:[]}));
} else {
 let buffered=""; const decoder=new TextDecoder();
 for await (const chunk of Bun.stdin.stream()) {
  buffered+=decoder.decode(chunk,{stream:true}); let end;
  while ((end=buffered.indexOf("\\n"))>=0) {
   const request=JSON.parse(buffered.slice(0,end)); buffered=buffered.slice(end+1);
   console.log(JSON.stringify({ok:true,request_id:request.request_id,pid:process.pid,args:Bun.argv.slice(4)}));
  }
 }
}
`,
    );
    await chmod(bridge, 0o700);
    let instance: Awaited<ReturnType<typeof start>> | undefined;
    try {
      instance = await start({
        bridge,
        client: "fixture",
        port: 0,
        workingDirectory: directory,
      });
      const origin = `http://127.0.0.1:${instance.server.port}`;
      const headers = {
        Authorization: `Bearer ${instance.token}`,
        "Content-Type": "application/json",
        "X-Studio-Session": crypto.randomUUID(),
      };
      const a = {
        "X-Studio-Database": "alpha",
        "X-Studio-Namespace": "analytics",
      };
      const b = { "X-Studio-Database": "beta", "X-Studio-Namespace": "public" };
      const post = (
        path: string,
        body: unknown = {},
        extra: Record<string, string> = {},
      ) =>
        fetch(origin + path, {
          method: "POST",
          headers: { ...headers, ...extra },
          body: JSON.stringify(body),
        });
      expect(
        (
          await fetch(origin + "/api/connections", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: "{}",
          })
        ).status,
      ).toBe(403);
      expect(
        (
          await post(
            "/api/connections",
            {},
            { Origin: "https://foreign.example" },
          )
        ).status,
      ).toBe(403);
      expect(
        (await post("/api/connections", {}, { "Content-Type": "text/plain" }))
          .status,
      ).toBe(415);
      const profileId = crypto.randomUUID();
      const profiles = await post("/api/connections", {
        request_id: profileId,
        action: "list",
      });
      expect(profiles.status).toBe(200);
      expect(await profiles.json()).toMatchObject({
        ok: true,
        request_id: profileId,
        connections: [],
      });
      const invalidHeaders: Record<string, string>[] = [
        { "X-Studio-Connection": "../profile" },
        { "X-Studio-Database": "Uppercase" },
        { "X-Studio-Namespace": "bad.path" },
        { "X-Studio-Session": "monitor" },
      ];
      for (const invalid of invalidHeaders) {
        expect(
          (
            await post(
              "/api/request",
              { request_id: crypto.randomUUID() },
              invalid,
            )
          ).status,
        ).toBe(400);
      }
      const telemetryA = await (await post("/api/telemetry", {}, a)).json();
      const cachedA = await (await post("/api/telemetry", {}, a)).json();
      const telemetryB = await (await post("/api/telemetry", {}, b)).json();
      expect(cachedA.request_id).toBe(telemetryA.request_id);
      expect(telemetryA.pid).not.toBe(telemetryB.pid);
      expect(telemetryA.args).toEqual([
        "--connection",
        "default",
        "--database",
        "alpha",
        "--namespace",
        "analytics",
      ]);
      expect(telemetryB.args).toContain("beta");
      expect(
        (await post("/api/request", { request_id: crypto.randomUUID() }, a))
          .status,
      ).toBe(200);
      expect(
        (await post("/api/request", { request_id: crypto.randomUUID() }, b))
          .status,
      ).toBe(409);
      expect((await post("/api/reconnect", {}, b)).status).toBe(200);
      expect(
        (await post("/api/request", { request_id: crypto.randomUUID() }, b))
          .status,
      ).toBe(200);
      const cancel = await (
        await post(
          "/api/cancel",
          {
            request_id: crypto.randomUUID(),
            action: "native",
            operation: '"Cancel"',
            transaction: "1",
          },
          b,
        )
      ).json();
      expect(cancel.pid).toBe(telemetryB.pid);
      expect(cancel.args).toContain("beta");
      expect(
        (
          await post(
            "/api/cancel",
            {
              request_id: crypto.randomUUID(),
              action: "native",
              operation: '"Commit"',
              transaction: "1",
            },
            b,
          )
        ).status,
      ).toBe(400);
      const otherHeaders = { ...b, "X-Studio-Connection": crypto.randomUUID() };
      const otherProfile = await (
        await post("/api/telemetry", {}, otherHeaders)
      ).json();
      expect(
        (
          await post("/api/connections", {
            request_id: crypto.randomUUID(),
            action: "save",
            revision: 0,
            profile: { id: "default", config: { address: "new-server:6432" } },
          })
        ).status,
      ).toBe(200);
      const refreshed = await (await post("/api/telemetry", {}, b)).json();
      expect(refreshed.pid).not.toBe(telemetryB.pid);
      const untouched = await (
        await post("/api/telemetry", {}, otherHeaders)
      ).json();
      expect(untouched.request_id).toBe(otherProfile.request_id);
    } finally {
      instance?.dispose();
      await rm(directory, { recursive: true, force: true });
    }
  });
}
