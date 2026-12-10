import { basename, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { randomBytes, timingSafeEqual } from "node:crypto";
import { Bridge } from "./bridge";

const headers = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "Content-Security-Policy":
    "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
};
/** What the browser may ask the database process to do. */
const ACTIONS = [
  "sources",
  "catalog",
  "browse",
  "query",
  "insert",
  "update",
  "delete",
  "graph",
  "diagrams",
];
const MAX_BODY = 512 * 1024;
/** The diagram frame: Mermaid needs inline styles, so it draws in a document of its own
 * that may run this Studio's scripts and nothing else, framed only by this Studio. */
export const FRAME = "/diagram-frame.html";
const frameHeaders = {
  ...headers,
  "Content-Security-Policy":
    "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'; base-uri 'none'; form-action 'none'",
};

function same(supplied: string, expected: string): boolean {
  const suppliedBytes = Buffer.from(supplied);
  const expectedBytes = Buffer.from(expected);
  return (
    suppliedBytes.byteLength === expectedBytes.byteLength &&
    timingSafeEqual(suppliedBytes, expectedBytes)
  );
}
/** A request from this Studio's own page: right host, no foreign origin, the launch secret. */
export function authorized(
  request: Request,
  origin: string,
  token: string,
): boolean {
  return (
    request.headers.get("host") === new URL(origin).host &&
    (!request.headers.has("origin") ||
      request.headers.get("origin") === origin) &&
    same(request.headers.get("authorization") ?? "", `Bearer ${token}`)
  );
}

type Started = {
  url: string;
  schema?: string;
  sources: {
    name: string;
    provider: string;
    configured: boolean;
    url_env: string;
  }[];
  token: boolean;
  color: boolean;
};
/** What the terminal shows once the Studio listens. Names from the schema are data. */
export function banner(started: Started): string {
  const paint = (code: string, text: string) =>
    started.color ? `\x1b[${code}m${text}\x1b[0m` : text;
  // A schema's names are printed as given, minus anything that would move the cursor.
  const plain = (text: string) => text.replace(/[\x00-\x1f\x7f-\x9f]/g, "?");
  const row = (label: string, value: string) =>
    `  ${paint("2", label.padEnd(12))}${value}`;
  const width = Math.max(0, ...started.sources.map((s) => s.name.length));
  const lines = [
    "",
    `  ${paint("1;32", "◆ Unified Studio")}`,
    "",
    row("Open", paint("1;36", started.url)),
  ];
  if (started.schema) lines.push(row("Schema", plain(started.schema)));
  started.sources.forEach((source, index) => {
    const state = source.configured
      ? paint("32", "ready")
      : paint(
          "33",
          source.url_env
            ? `${plain(source.url_env)} is not set`
            : 'no url env("NAME")',
        );
    lines.push(
      row(
        index ? "" : "Datasources",
        `${plain(source.name).padEnd(width)}  ${paint("2", source.provider === "redis" ? "Redis     " : "PostgreSQL")}  ${state}`,
      ),
    );
  });
  lines.push(
    "",
    paint(
      "2",
      `  ${started.token ? "The address holds this launch's secret: share it with nobody." : "Local only. The first browser to open the address holds this launch."} Ctrl+C stops the Studio; the databases are untouched.`,
    ),
    "",
  );
  return lines.join("\n");
}

export async function start(options: {
  /** The command that answers requests, such as `[udb, "_studio-session", file]`. */
  bridge: string[];
  port: number;
  open?: boolean;
  /**
   * Print the launch secret in the address. Without this the address is plain and the
   * secret goes, once, to the first browser that loads the page.
   */
  token?: boolean;
  /** The schema file, as the start message names it. */
  schema?: string;
}) {
  const build = await Bun.build({
    entrypoints: [
      join(import.meta.dir, "src/index.html"),
      join(import.meta.dir, "src/diagram-frame.html"),
    ],
    minify: true,
    target: "browser",
  });
  if (!build.success) throw new Error(build.logs.map(String).join("\n"));
  const assets = new Map<string, Blob>(
    build.outputs.map((asset) => [`/${basename(asset.path)}`, asset]),
  );
  // Loopback is open to every user and program of the machine, so every launch has a
  // secret and every API call must carry it.
  const token = randomBytes(32).toString("hex");
  // The plain address has no secret to give, so the first load of the page is handed it
  // and keeps it in that browser. A later load, or another program, gets a locked page.
  let claimable = !options.token;
  const styleNonce = randomBytes(16).toString("base64");
  const responseHeaders = {
    ...headers,
    "Content-Security-Policy": headers["Content-Security-Policy"].replace(
      "style-src 'self'",
      `style-src 'self' 'nonce-${styleNonce}'`,
    ),
  };
  // Statistics have their own process, so a long statement does not stall the charts.
  const requests = new Bridge(options.bridge);
  const monitor = new Bridge(options.bridge);
  const samples = new Map<string, { at: number; value: Promise<string> }>();
  const reply = (body: unknown, status = 200) =>
    Response.json(body, { status, headers: responseHeaders });
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: options.port,
    maxRequestBodySize: MAX_BODY,
    idleTimeout: 255,
    async fetch(request): Promise<Response> {
      const origin = `http://127.0.0.1:${server.port}`;
      const url = new URL(request.url);
      if (request.headers.get("host") !== new URL(origin).host)
        return reply({ error: "Invalid host" }, 403);
      if (url.pathname.startsWith("/api/")) {
        if (request.method !== "POST") return reply({ error: "Use POST" }, 405);
        if (!authorized(request, origin, token))
          return reply(
            {
              error:
                "This session is locked. Another browser opened this launch first, or Studio restarted: start it again, or use --token for an address that carries the secret.",
            },
            403,
          );
        if (url.pathname === "/api/unlock") return reply({ ok: true });
        if (
          request.headers.get("content-type")?.split(";")[0] !==
          "application/json"
        )
          return reply({ error: "Use application/json" }, 415);
        let body: Record<string, unknown>;
        try {
          body = await request.json();
          if (!body || typeof body !== "object" || Array.isArray(body))
            throw Error();
        } catch {
          return reply({ error: "A request is one JSON object." }, 400);
        }
        const id = crypto.randomUUID();
        try {
          let result: string;
          if (url.pathname === "/api/stats") {
            const source = String(body.datasource ?? "");
            const now = Date.now();
            let sample = samples.get(source);
            // Tabs watching one datasource share a reading; it is at most two seconds old.
            if (!sample || now - sample.at >= 2000) {
              sample = {
                at: now,
                value: monitor.request({
                  request_id: id,
                  action: "stats",
                  datasource: source,
                }),
              };
              samples.set(source, sample);
              sample.value.catch(() => samples.delete(source));
            }
            result = await sample.value;
          } else if (
            url.pathname === "/api/request" &&
            ACTIONS.includes(body.action as string)
          ) {
            result = await requests.request({ ...body, request_id: id });
          } else {
            return reply({ error: "Unknown request." }, 400);
          }
          return new Response(result, {
            headers: { ...responseHeaders, "Content-Type": "application/json" },
          });
        } catch (error) {
          const message =
            error instanceof Error ? error.message : "Unknown failure";
          return reply(
            { ok: false, error: message },
            message.includes("busy") ? 429 : 502,
          );
        }
      }
      if (request.method !== "GET") return reply({ error: "Use GET" }, 405);
      const asset = assets.get(
        url.pathname === "/" ? "/index.html" : url.pathname,
      );
      if (!asset) return reply({ error: "Not found" }, 404);
      if (url.pathname === FRAME)
        return new Response(asset, {
          headers: { ...frameHeaders, "Content-Type": asset.type },
        });
      const page = asset.type.startsWith("text/html");
      // Only a person opening the address claims the launch: a top-level navigation typed,
      // bookmarked or reloaded. An image, frame, script or fetch that another site points
      // here is none of those, so it cannot use the claim up.
      const fetched = (name: string) =>
        request.headers.get(`sec-fetch-${name}`);
      const opened =
        url.pathname === "/" &&
        fetched("mode") === "navigate" &&
        fetched("dest") === "document" &&
        ["none", "same-origin"].includes(fetched("site") ?? "");
      const claim =
        page && claimable && opened
          ? `<meta name="studio-launch" content="${token}">`
          : "";
      if (claim) claimable = false;
      const body = page
        ? (await asset.text()).replace(
            "</head>",
            `${claim}<meta name="studio-style-nonce" content="${styleNonce}"><meta property="csp-nonce" nonce="${styleNonce}"></head>`,
          )
        : asset;
      return new Response(body, {
        headers: { ...responseHeaders, "Content-Type": asset.type },
      });
    },
  });
  const url = `http://127.0.0.1:${server.port}/${options.token ? `#${token}` : ""}`;
  let sources: Started["sources"] = [];
  try {
    sources =
      JSON.parse(
        await requests.request({ request_id: "start", action: "sources" }),
      ).sources ?? [];
  } catch {
    // The page reports a schema it cannot read; the address is still worth printing.
  }
  console.log(
    banner({
      url,
      schema: options.schema,
      sources,
      token: !!options.token,
      color: !!process.stdout.isTTY && !process.env.NO_COLOR,
    }),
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
      requests.dispose();
      monitor.dispose();
      server.stop(true);
    },
  };
}

if (import.meta.main) {
  const { values } = parseArgs({
    args: Bun.argv.slice(2),
    options: {
      schema: { type: "string" },
      bridge: { type: "string" },
      port: { type: "string", default: "5555" },
      open: { type: "boolean", default: false },
      token: { type: "boolean", default: false },
      label: { type: "string" },
    },
    strict: true,
  });
  if (!values.schema || !values.bridge)
    throw new Error("Launch with: udb studio FILE");
  const port = Number(values.port);
  if (!Number.isInteger(port) || port < 0 || port > 65535)
    throw new Error("Invalid web port");
  await start({
    bridge: [resolve(values.bridge), "_studio-session", resolve(values.schema)],
    port,
    open: values.open,
    token: values.token,
    schema: values.label ?? values.schema,
  });
}
