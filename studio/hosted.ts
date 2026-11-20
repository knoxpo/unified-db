// HTTP transport only. Rust owns accounts, sessions and encrypted credential storage.
import { parseArgs } from "node:util";
import { BridgeSessions, changedConnection } from "./bridge";
import { start, type HostedAdapter } from "./server";

type Scope = { user: string; sessions: BridgeSessions };
class Control {
  private child: Bun.Subprocess<"pipe", "pipe", "pipe">;
  private pending = new Map<
    string,
    {
      resolve: (value: any) => void;
      reject: (error: Error) => void;
      timer: ReturnType<typeof setTimeout>;
    }
  >();
  private readyResolve!: () => void;
  private readyReject!: (error: Error) => void;
  readonly ready = new Promise<void>((resolve, reject) => {
    this.readyResolve = resolve;
    this.readyReject = reject;
  });
  onStop = () => {};
  private stopped = false;
  constructor(bridge: string) {
    this.child = Bun.spawn([bridge, "_studio-host"], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    });
    void this.read();
    void this.child.exited.then(() =>
      this.stop(
        new Error(
          "Studio control service stopped; reconcile pending writes before retrying.",
        ),
      ),
    );
    void new Response(this.child.stderr).text().then((text) => {
      if (text) console.error(text.slice(0, 2048));
    });
  }
  private async read() {
    const reader = this.child.stdout.getReader();
    const decoder = new TextDecoder("utf-8", { fatal: true });
    let buffer = "";
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        if (Buffer.byteLength(buffer) > 2 * 1024 * 1024)
          throw Error("Oversized control response");
        let end: number;
        while ((end = buffer.indexOf("\n")) >= 0) {
          const line = buffer.slice(0, end);
          buffer = buffer.slice(end + 1);
          if (Buffer.byteLength(line) > 1024 * 1024)
            throw Error("Oversized control frame");
          const value = JSON.parse(line);
          if (value.ready === true) {
            this.readyResolve();
            continue;
          }
          const pending = this.pending.get(value.id);
          if (!pending) throw Error("Uncorrelated control response");
          clearTimeout(pending.timer);
          this.pending.delete(value.id);
          if (value.ok) pending.resolve(value.result);
          else
            pending.reject(
              Error(value.error || "Studio control request failed"),
            );
        }
      }
      throw Error("Studio control stream closed");
    } catch (error) {
      this.stop(
        error instanceof Error ? error : Error("Studio control failed"),
      );
    } finally {
      reader.releaseLock();
    }
  }
  async call(body: Record<string, unknown>): Promise<any> {
    if (this.stopped || this.pending.size >= 64)
      throw Error("Studio control is stopped or busy");
    const id = crypto.randomUUID();
    const frame = JSON.stringify({ ...body, id }) + "\n";
    if (Buffer.byteLength(frame) > 1024 * 1024)
      throw Error("Request exceeds 1 MiB");
    return new Promise((resolve, reject) => {
      const timer = setTimeout(
        () =>
          this.stop(
            Error(
              "Studio control timed out; outcome may be unknown. Reload before retrying.",
            ),
          ),
        120_000,
      );
      this.pending.set(id, { resolve, reject, timer });
      try {
        this.child.stdin.write(frame);
        void Promise.resolve(this.child.stdin.flush()).catch(() =>
          this.stop(
            Error("Studio control write failed; outcome may be unknown"),
          ),
        );
      } catch {
        this.stop(Error("Studio control write failed; outcome may be unknown"));
      }
    });
  }
  stop(error = Error("Studio stopped")) {
    if (this.stopped) return;
    this.stopped = true;
    this.child.kill();
    this.readyReject(error);
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer);
      pending.reject(error);
    }
    this.pending.clear();
    this.onStop();
  }
}
function cookie(request: Request): string {
  const values = (request.headers.get("cookie") ?? "")
    .split(";")
    .map((v) => v.trim())
    .filter((v) => v.startsWith("__Host-studio="));
  const token =
    values.length === 1 ? values[0]!.slice("__Host-studio=".length) : "";
  return /^[a-f0-9]{64}$/.test(token) ? token : "";
}
export async function hosted(bridge: string) {
  const url = new URL(process.env.STUDIO_PUBLIC_URL ?? "");
  if (
    url.protocol !== "https:" ||
    url.username ||
    url.password ||
    url.pathname !== "/" ||
    url.search ||
    url.hash
  )
    throw Error(
      "STUDIO_PUBLIC_URL must be an HTTPS origin, for example https://db-admin.example.com",
    );
  const origin = url.origin;
  const port = Number(process.env.STUDIO_PORT ?? "5555");
  if (!Number.isInteger(port) || port < 1 || port > 65535)
    throw Error("Invalid STUDIO_PORT");
  const control = new Control(bridge);
  await control.ready;
  const scopes = new Map<string, Scope>();
  const changing = new Set<string>();
  const budget = { total: 0 };
  const revoke = (user: string) => {
    for (const [id, scope] of scopes)
      if (scope.user === user) {
        scope.sessions.dispose();
        scopes.delete(id);
      }
  };
  const csrfBody = (request: Request, action: string) => ({
    token: cookie(request),
    csrf: request.headers.get("X-Studio-CSRF") ?? "",
    action,
  });
  const adapter: HostedAdapter = {
    origin,
    async authorize(request) {
      const result = await control.call(csrfBody(request, "authorize"));
      if (changing.has(result.user.id))
        throw Error("Connection profiles are changing; retry after reloading.");
      let scope = scopes.get(result.scope);
      if (!scope) {
        scope = {
          user: result.user.id,
          sessions: new BridgeSessions({
            bridge,
            client: result.client,
            workingDirectory: process.cwd(),
            budget,
          }),
        };
        scopes.set(result.scope, scope);
      }
      scope.sessions.setClientPath(result.client);
      return {
        sessions: scope.sessions,
        scope: result.scope,
        user: result.user.id,
      };
    },
    async profiles(request, auth, body) {
      const value = JSON.parse(body);
      const connection = changedConnection(body);
      if (connection) {
        if (
          changing.has(auth.user) ||
          [...scopes.values()].some(
            (scope) =>
              scope.user === auth.user &&
              scope.sessions.connectionBusy(connection),
          )
        )
          throw Error(
            "Connection profile is busy. Wait for submitted requests before changing it.",
          );
        changing.add(auth.user);
      }
      let retire = false;
      try {
        const result = await control.call({
          ...csrfBody(request, "profiles"),
          body,
        });
        retire = true;
        return JSON.stringify({ ...result, request_id: value.request_id });
      } catch (error) {
        retire = /outcome.*unknown/i.test(
          error instanceof Error ? error.message : "",
        );
        throw error;
      } finally {
        if (connection) {
          if (retire) {
            for (const scope of scopes.values())
              if (scope.user === auth.user)
                scope.sessions.invalidateConnection(connection);
          }
          changing.delete(auth.user);
        }
      }
    },
    async api(request, pathname, responseHeaders) {
      if (!pathname.startsWith("/api/auth/") && pathname !== "/api/accounts")
        return;
      const sessionRead = pathname === "/api/auth/session";
      if (
        (sessionRead && request.method !== "GET") ||
        (!sessionRead && request.method !== "POST")
      )
        return Response.json(
          { error: "Unsupported method" },
          { status: 405, headers: responseHeaders },
        );
      if (
        (!sessionRead || request.headers.has("origin")) &&
        request.headers.get("origin") !== origin
      )
        return Response.json(
          { error: "Invalid origin" },
          { status: 403, headers: responseHeaders },
        );
      let body: any = {};
      let raw = "{}";
      try {
        if (!sessionRead) {
          if (
            request.headers.get("content-type")?.split(";")[0] !==
            "application/json"
          )
            return Response.json(
              { error: "Use application/json" },
              { status: 415, headers: responseHeaders },
            );
          const text = await request.text();
          if (Buffer.byteLength(text) > 1024 * 1024)
            throw Error("Request exceeds 1 MiB");
          body = JSON.parse(text);
          raw = text;
        }
        let action: string;
        if (pathname === "/api/accounts") {
          if (
            !["users", "create_user", "disable_user", "reset_user"].includes(
              body.action,
            )
          )
            throw Error("Unsupported account action");
          action = body.action;
        } else {
          const actions: Record<string, string> = {
            "/api/auth/session": "session",
            "/api/auth/login": "login",
            "/api/auth/logout": "logout",
            "/api/auth/password": "password",
          };
          action = actions[pathname] ?? "";
          if (!action)
            return Response.json(
              { error: "Not found" },
              { status: 404, headers: responseHeaders },
            );
        }
        const result = await control.call({
          raw,
          ...csrfBody(request, action),
        });
        const headers = new Headers(responseHeaders);
        if (action === "login") {
          headers.set(
            "Set-Cookie",
            `__Host-studio=${result.token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=28800`,
          );
          delete result.token;
        }
        if (result.revoked_user) {
          revoke(result.revoked_user);
          if (action === "logout" || action === "password")
            headers.set(
              "Set-Cookie",
              "__Host-studio=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0",
            );
        }
        delete result.scope;
        return Response.json({ ok: true, ...result }, { headers });
      } catch (error) {
        return Response.json(
          {
            ok: false,
            error:
              error instanceof Error ? error.message : "Authentication failed",
          },
          { status: 403, headers: responseHeaders },
        );
      }
    },
  };
  const instance = await start({
    client: "",
    bridge,
    port,
    workingDirectory: process.cwd(),
    hosted: adapter,
  });
  const maintenance = setInterval(() => {
    void control
      .call({ action: "live" })
      .then((result) => {
        const live = new Set(result.scopes);
        for (const [id, scope] of scopes)
          if (!live.has(id)) {
            scope.sessions.dispose();
            scopes.delete(id);
          }
      })
      .catch(() => {});
  }, 1000);
  maintenance.unref();
  const dispose = () => {
    clearInterval(maintenance);
    for (const scope of scopes.values()) scope.sessions.dispose();
    scopes.clear();
    instance.dispose();
    control.stop();
  };
  control.onStop = dispose;
  process.once("SIGTERM", dispose);
  process.once("SIGINT", dispose);
  return { ...instance, dispose };
}
if (import.meta.main) {
  const { values } = parseArgs({
    args: Bun.argv.slice(2),
    options: { bridge: { type: "string" } },
    strict: true,
  });
  if (!values.bridge) throw Error("Use db-admin studio --hosted");
  await hosted(values.bridge);
}
