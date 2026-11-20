import { parse, stringify } from "lossless-json";

const INPUT_LIMIT = 16 * 1024 * 1024;
const OUTPUT_LIMIT = 16 * 1024 * 1024;
const SESSION_LIMIT = 16;
const MONITOR_LIMIT = 16;
const QUEUE_LIMIT = 4;
const EXPIRY_MS = 65_000;
const KEEPALIVE_MS = 10_000;
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const unknownOutcome =
  "Connection lost. Outcome may be unknown. Reconcile the request ID before retrying a write.";

export type BridgeContext = Readonly<{
  connection: string;
  database: string;
  namespace: string;
}>;

export function bridgeContext(context?: Partial<BridgeContext>): BridgeContext {
  const connection = context?.connection ?? "default";
  const database = context?.database ?? "default";
  const namespace = context?.namespace ?? "public";
  if (connection !== "default" && !uuid.test(connection))
    throw new Error("Connection must be default or a saved profile UUID.");
  if (!/^[a-z0-9_-]{1,63}$/.test(database))
    throw new Error(
      "Database names require 1..63 lowercase letters, digits, underscores or hyphens.",
    );
  if (!/^[A-Za-z_][A-Za-z0-9_]{0,127}$/.test(namespace))
    throw new Error(
      "Namespace must be an identifier of at most 128 characters.",
    );
  return Object.freeze({
    connection: connection.toLowerCase(),
    database,
    namespace,
  });
}

export function contextKey(context: BridgeContext): string {
  return JSON.stringify([
    context.connection,
    context.database,
    context.namespace,
  ]);
}

export function changedConnection(body: string): string | undefined {
  const value = parse(body);
  if (!value || typeof value !== "object" || !("action" in value)) return;
  let id: unknown;
  if (value.action === "remove" && "id" in value) id = value.id;
  if (
    value.action === "save" &&
    "profile" in value &&
    value.profile &&
    typeof value.profile === "object" &&
    "id" in value.profile
  )
    id = value.profile.id;
  if (typeof id === "string" && (id === "default" || uuid.test(id)))
    return id.toLowerCase();
}

function requestFrame(body: string, newline: boolean) {
  if (Buffer.byteLength(body) > INPUT_LIMIT)
    throw new Error("Request exceeds 16 MiB. Request was not submitted.");
  const request: unknown = parse(body);
  if (
    !request ||
    typeof request !== "object" ||
    !("request_id" in request) ||
    typeof request.request_id !== "string" ||
    !request.request_id
  )
    throw new Error("A request_id is required. Request was not submitted.");
  const frame = stringify(request)!;
  if (Buffer.byteLength(frame) + Number(newline) > INPUT_LIMIT)
    throw new Error("Request exceeds 16 MiB. Request was not submitted.");
  return { id: request.request_id, frame };
}

async function boundedOutput(
  stream: ReadableStream<Uint8Array>,
  maximum: number,
): Promise<string> {
  const reader = stream.getReader();
  const parts: Uint8Array[] = [];
  let length = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.length;
      if (length > maximum)
        throw new Error("Bridge response exceeds its size limit.");
      parts.push(value);
    }
    const bytes = new Uint8Array(length);
    let offset = 0;
    for (const part of parts) {
      bytes.set(part, offset);
      offset += part.length;
    }
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } finally {
    reader.releaseLock();
  }
}

type Job = {
  id: string;
  frame: string;
  user: boolean;
  resolve: (response: string) => void;
  reject: (error: Error) => void;
  done: () => void;
  completed: Promise<void>;
};
type Session = {
  id: string;
  context: BridgeContext;
  monitor: boolean;
  obsolete?: boolean;
  child: Bun.Subprocess<"pipe", "pipe", "ignore">;
  queue: Job[];
  active?: Job;
  pumping: boolean;
  poisoned: boolean;
  users: number;
  lastSeen: number;
  lastActivity: number;
};

/** Owns one native connection and its transactions for each browser tab. */
export class BridgeSessions {
  private readonly sessions = new Map<string, Session>();
  private readonly profileChildren = new Set<
    Bun.Subprocess<"pipe", "pipe", "ignore">
  >();
  private readonly timer: ReturnType<typeof setInterval>;
  private disposed = false;

  constructor(
    private readonly options: {
      bridge: string;
      client: string;
      workingDirectory: string;
      budget?: { total: number };
    },
  ) {
    this.timer = setInterval(() => this.maintain(), 1_000);
    this.timer.unref();
  }

  async request(
    sessionId: string,
    body: string,
    context?: BridgeContext,
  ): Promise<string> {
    if (this.disposed) throw new Error("Studio bridge is stopped.");
    // Compatibility for internal callers; HTTP accepts only tab UUIDs.
    if (sessionId === "monitor") return this.monitor(body, context);
    if (!uuid.test(sessionId))
      throw new Error("A browser-tab UUID is required.");
    return this.submit(sessionId, body, bridgeContext(context), false);
  }

  async monitor(body: string, context?: BridgeContext): Promise<string> {
    const selected = bridgeContext(context);
    return this.submit(`monitor:${contextKey(selected)}`, body, selected, true);
  }

  private submit(
    sessionId: string,
    body: string,
    context: BridgeContext,
    monitor: boolean,
  ): Promise<string> {
    if (this.disposed) throw new Error("Studio bridge is stopped.");
    const request = requestFrame(body, true);
    this.maintain();
    let session = this.sessions.get(sessionId);
    if (!session) {
      const count = [...this.sessions.values()].filter(
        (existing) => existing.monitor === monitor,
      ).length;
      if (!monitor && count >= SESSION_LIMIT)
        throw new Error(
          "Studio has 16 active tabs. Request was not submitted.",
        );
      if (monitor && count >= MONITOR_LIMIT)
        throw new Error(
          "Studio has 16 active monitoring contexts. Request was not submitted.",
        );
      session = this.create(sessionId, context, monitor);
      this.sessions.set(sessionId, session);
    }
    if (session.obsolete)
      throw new Error(
        "Connection profile changed. Wait for submitted requests, then reconnect before sending more requests.",
      );
    if (contextKey(session.context) !== contextKey(context))
      throw new Error(
        "This tab is connected to another context. Reconnect before changing connection, database or namespace.",
      );
    if (session.poisoned) throw new Error(unknownOutcome);
    if (session.users >= QUEUE_LIMIT)
      throw new Error("This tab is busy. Request was not submitted.");
    if (
      session.active?.id === request.id ||
      session.queue.some((job) => job.id === request.id)
    )
      throw new Error(
        "This request_id is already pending. Request was not submitted.",
      );
    session.lastSeen = Date.now();
    return this.enqueue(session, request.id, request.frame, true);
  }

  async profiles(body: string): Promise<string> {
    if (this.disposed) throw new Error("Studio bridge is stopped.");
    const request = requestFrame(body, false);
    const connection = changedConnection(request.frame);
    if (
      connection &&
      [...this.sessions.values()].some(
        (session) =>
          session.context.connection === connection && session.users > 0,
      )
    )
      throw new Error(
        "Connection profile is busy. Wait for its submitted requests before editing or removing it.",
      );
    if (this.profileChildren.size >= 4)
      throw new Error(
        "Connection management is busy. Request was not submitted.",
      );
    const child = Bun.spawn(
      [this.options.bridge, "_studio-profiles", this.options.client],
      {
        cwd: this.options.workingDirectory,
        stdin: "pipe",
        stdout: "pipe",
        stderr: "ignore",
      },
    );
    this.profileChildren.add(child);
    const timer = setTimeout(() => child.kill(), 610_000);
    timer.unref();
    const output = boundedOutput(child.stdout, INPUT_LIMIT).then(
      (value) => ({ value, error: undefined }),
      (error) => {
        child.kill();
        return { value: undefined, error };
      },
    );
    try {
      child.stdin.write(request.frame);
      await child.stdin.flush();
      await child.stdin.end();
      const result = await output;
      const code = await child.exited;
      if (result.error || code !== 0 || result.value === undefined)
        throw new Error("Profile bridge stopped.");
      const response: unknown = parse(result.value);
      if (
        !response ||
        typeof response !== "object" ||
        !("request_id" in response) ||
        response.request_id !== request.id
      )
        throw new Error("Uncorrelated profile response.");
      if (
        connection &&
        (("ok" in response && response.ok === true) ||
          ("error" in response &&
            typeof response.error === "string" &&
            /outcome unknown/i.test(response.error)))
      )
        this.invalidateConnection(connection);
      return result.value;
    } catch {
      if (connection) this.invalidateConnection(connection);
      throw new Error(
        `Connection profile save outcome may be unknown. Reload connections before retrying. Request ID: ${request.id}`,
      );
    } finally {
      clearTimeout(timer);
      child.kill();
      this.profileChildren.delete(child);
    }
  }

  invalidateConnection(connection: string): void {
    for (const session of this.sessions.values()) {
      if (session.context.connection === connection) {
        session.obsolete = true;
        this.retire(session);
      }
    }
  }

  connectionBusy(connection: string): boolean {
    return [...this.sessions.values()].some(
      (session) =>
        session.context.connection === connection && session.users > 0,
    );
  }

  setClientPath(client: string): void {
    this.options.client = client;
  }

  private retire(session: Session): void {
    if (session.obsolete && !session.users) {
      this.poison(session);
      if (this.sessions.get(session.id) === session)
        this.sessions.delete(session.id);
    }
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    clearInterval(this.timer);
    for (const session of this.sessions.values()) this.poison(session);
    for (const child of this.profileChildren) child.kill();
    this.sessions.clear();
  }

  reconnect(sessionId: string, context?: BridgeContext): string[] {
    if (!uuid.test(sessionId))
      throw new Error("A browser-tab UUID is required.");
    const session = this.sessions.get(sessionId);
    if (session?.users)
      throw new Error(
        "Wait for this tab's pending requests before reconnecting.",
      );
    const relevant = new Set([contextKey(bridgeContext(context))]);
    if (session) {
      relevant.add(contextKey(session.context));
      this.poison(session);
      this.sessions.delete(sessionId);
    }
    for (const key of relevant) {
      const monitor = this.sessions.get(`monitor:${key}`);
      if (monitor?.poisoned) this.sessions.delete(monitor.id);
    }
    return [...relevant];
  }

  private create(
    id: string,
    context: BridgeContext,
    monitor: boolean,
  ): Session {
    if (this.options.budget && this.options.budget.total >= 32)
      throw new Error("Studio has reached its shared native session limit.");
    const child = Bun.spawn(
      [
        this.options.bridge,
        "_studio-session",
        this.options.client,
        "--connection",
        context.connection,
        "--database",
        context.database,
        "--namespace",
        context.namespace,
      ],
      {
        cwd: this.options.workingDirectory,
        stdin: "pipe",
        stdout: "pipe",
        stderr: "ignore",
      },
    );
    const session: Session = {
      id,
      context,
      monitor,
      child,
      queue: [],
      pumping: false,
      poisoned: false,
      users: 0,
      lastSeen: Date.now(),
      lastActivity: Date.now(),
    };
    if (this.options.budget) this.options.budget.total++;
    void this.read(session);
    void child.exited.then(
      () => this.poison(session),
      () => this.poison(session),
    );
    return session;
  }

  private enqueue(
    session: Session,
    id: string,
    frame: string,
    user: boolean,
  ): Promise<string> {
    return new Promise((resolve, reject) => {
      let done!: () => void;
      const completed = new Promise<void>((finish) => (done = finish));
      session.queue.push({ id, frame, user, resolve, reject, done, completed });
      if (user) session.users++;
      void this.pump(session);
    });
  }

  private async pump(session: Session): Promise<void> {
    if (session.pumping || session.poisoned) return;
    session.pumping = true;
    try {
      while (session.queue.length && !session.poisoned) {
        const job = session.queue.shift()!;
        session.active = job;
        session.child.stdin.write(job.frame + "\n");
        await session.child.stdin.flush();
        await job.completed;
      }
    } catch {
      this.poison(session);
    } finally {
      session.pumping = false;
    }
  }

  private finish(session: Session, job: Job): void {
    if (job.user) {
      session.users--;
      session.lastSeen = Date.now();
    }
    session.lastActivity = Date.now();
    job.done();
    this.retire(session);
  }

  private poison(session: Session): void {
    if (session.poisoned) return;
    session.poisoned = true;
    if (this.options.budget) this.options.budget.total--;
    session.child.kill();
    for (const job of [session.active, ...session.queue]) {
      if (!job) continue;
      job.reject(new Error(`${unknownOutcome} Request ID: ${job.id}`));
      this.finish(session, job);
    }
    session.active = undefined;
    session.queue.length = 0;
  }

  private async read(session: Session): Promise<void> {
    const reader = session.child.stdout.getReader();
    const decoder = new TextDecoder("utf-8", { fatal: true });
    let parts: Uint8Array[] = [];
    let length = 0;
    try {
      while (!session.poisoned) {
        const { done, value } = await reader.read();
        if (done) break;
        let offset = 0;
        while (offset < value.length && !session.poisoned) {
          const end = value.indexOf(10, offset);
          const part = value.subarray(offset, end < 0 ? value.length : end);
          length += part.length;
          if (length > OUTPUT_LIMIT) throw new Error("Oversized bridge frame");
          parts.push(part);
          if (end < 0) break;
          const bytes = new Uint8Array(length);
          let position = 0;
          for (const segment of parts) {
            bytes.set(segment, position);
            position += segment.length;
          }
          const raw = decoder.decode(bytes);
          const response: unknown = parse(raw);
          const job = session.active;
          if (
            !job ||
            !response ||
            typeof response !== "object" ||
            !("request_id" in response) ||
            response.request_id !== job.id
          )
            throw new Error("Uncorrelated bridge frame");
          session.active = undefined;
          job.resolve(raw);
          this.finish(session, job);
          parts = [];
          length = 0;
          offset = end + 1;
        }
      }
    } catch {
      // Never replay a request after a partial write, invalid response, or disconnect.
    } finally {
      this.poison(session);
      reader.releaseLock();
    }
  }

  private maintain(): void {
    const now = Date.now();
    for (const [id, session] of this.sessions) {
      if (!session.users && now - session.lastSeen >= EXPIRY_MS) {
        this.poison(session);
        this.sessions.delete(id);
      } else if (
        !session.poisoned &&
        !session.active &&
        !session.queue.length &&
        now - session.lastActivity >= KEEPALIVE_MS
      ) {
        const request_id = crypto.randomUUID();
        session.lastActivity = now;
        void this.enqueue(
          session,
          request_id,
          JSON.stringify({
            request_id,
            action: "native",
            operation: '"Capabilities"',
            transaction: null,
          }),
          false,
        ).catch(() => {});
      }
    }
  }
}

if (process.env.NODE_ENV === "test") {
  const { test, expect, setSystemTime } = await import("bun:test");
  async function fixture() {
    const { mkdtemp, chmod, rm } = await import("node:fs/promises");
    const { tmpdir } = await import("node:os");
    const { join } = await import("node:path");
    const directory = await mkdtemp(join(tmpdir(), "studio-context-"));
    const bridge = join(directory, "bridge");
    await Bun.write(
      bridge,
      `#!${process.execPath}
if (Bun.argv[2] === "_studio-profiles") {
  const request = JSON.parse(await Bun.stdin.text());
  if (request.delay) await Bun.sleep(request.delay);
  if (request.fail === "huge") await Bun.write(Bun.stdout,"x".repeat(1024*1024+1));
  else console.log(JSON.stringify({ok:true,request_id:request.fail === "id" ? "wrong" : request.request_id,pid:process.pid}));
} else {
  let buffered="",sequence=0; const decoder=new TextDecoder();
  for await (const chunk of Bun.stdin.stream()) {
    buffered+=decoder.decode(chunk,{stream:true}); let end;
    while ((end=buffered.indexOf("\\n"))>=0) {
      const request=JSON.parse(buffered.slice(0,end)); buffered=buffered.slice(end+1);
      if (request.delay) await Bun.sleep(request.delay);
      if (request.fail) process.exit(1);
      console.log(JSON.stringify({request_id:request.request_id,pid:process.pid,sequence:++sequence,args:Bun.argv.slice(4)}));
    }
  }
}
`,
    );
    await chmod(bridge, 0o700);
    const sessions = new BridgeSessions({
      bridge,
      client: "fixture",
      workingDirectory: directory,
    });
    return {
      sessions,
      close: async () => {
        sessions.dispose();
        await rm(directory, { recursive: true, force: true });
      },
    };
  }
  const body = (extra = {}) =>
    JSON.stringify({
      request_id: crypto.randomUUID(),
      action: "native",
      ...extra,
    });

  test("contexts freeze per tab until idle reconnect and pass exact native argv", async () => {
    const { sessions, close } = await fixture();
    const tab = crypto.randomUUID(),
      peer = crypto.randomUUID();
    const a = bridgeContext({ database: "alpha", namespace: "Analytics" });
    const b = bridgeContext({
      connection: crypto.randomUUID(),
      database: "beta",
      namespace: "public",
    });
    try {
      const first = JSON.parse(await sessions.request(tab, body(), a));
      expect(first.args).toEqual([
        "--connection",
        "default",
        "--database",
        "alpha",
        "--namespace",
        "Analytics",
      ]);
      await expect(sessions.request(tab, body(), b)).rejects.toThrow(
        "Reconnect before changing",
      );
      const untouched = JSON.parse(await sessions.request(peer, body(), a));
      const pending = sessions.request(tab, body({ delay: 40 }), a);
      expect(() => sessions.reconnect(tab, b)).toThrow("pending requests");
      await pending;
      sessions.reconnect(tab, b);
      const next = JSON.parse(await sessions.request(tab, body(), b));
      expect(next.pid).not.toBe(first.pid);
      expect(next.args).toEqual([
        "--connection",
        b.connection,
        "--database",
        "beta",
        "--namespace",
        "public",
      ]);
      expect(JSON.parse(await sessions.request(peer, body(), a)).pid).toBe(
        untouched.pid,
      );
      expect(() => bridgeContext({ database: "../escape" })).toThrow();
      expect(() => bridgeContext({ namespace: "a.b" })).toThrow();
      await expect(
        sessions.request(`monitor:${contextKey(a)}`, body(), a),
      ).rejects.toThrow("UUID");
    } finally {
      await close();
    }
  });

  test("monitor connections share only matching contexts, bound cardinality and expire idle", async () => {
    const { sessions, close } = await fixture();
    try {
      const a = bridgeContext({ database: "db0" }),
        b = bridgeContext({ database: "db1" });
      const first = JSON.parse(await sessions.monitor(body(), a));
      expect(JSON.parse(await sessions.monitor(body(), a)).pid).toBe(first.pid);
      const other = JSON.parse(await sessions.monitor(body(), b));
      expect(other.pid).not.toBe(first.pid);
      await expect(sessions.monitor(body({ fail: true }), a)).rejects.toThrow(
        "Outcome may be unknown",
      );
      sessions.reconnect(crypto.randomUUID(), a);
      expect(JSON.parse(await sessions.monitor(body(), a)).pid).not.toBe(
        first.pid,
      );
      expect(JSON.parse(await sessions.monitor(body(), b)).pid).toBe(other.pid);
      await Promise.all(
        Array.from({ length: 14 }, (_, i) =>
          sessions.monitor(body(), bridgeContext({ database: `db${i + 2}` })),
        ),
      );
      await expect(
        sessions.monitor(body(), bridgeContext({ database: "seventeenth" })),
      ).rejects.toThrow("16 active monitoring");
      setSystemTime(Date.now() + 70_000);
      (sessions as unknown as { maintain(): void }).maintain();
      const fresh = JSON.parse(await sessions.monitor(body(), a));
      expect(fresh.sequence).toBe(1);
      expect(fresh.args).toContain("db0");
    } finally {
      setSystemTime();
      await close();
    }
  });

  test("profile one-shot requests are bounded, correlated, concurrent and never replayed", async () => {
    const { sessions, close } = await fixture();
    try {
      const pending = Array.from({ length: 4 }, () =>
        sessions.profiles(body({ action: "list", delay: 50 })),
      );
      await expect(sessions.profiles(body({ action: "list" }))).rejects.toThrow(
        "busy",
      );
      expect(
        (await Promise.all(pending)).every((raw) => JSON.parse(raw).ok),
      ).toBe(true);
      for (const fail of ["id", "huge"])
        await expect(
          sessions.profiles(body({ action: "list", fail })),
        ).rejects.toThrow("Reload connections");
      await expect(
        sessions.profiles("x".repeat(INPUT_LIMIT + 1)),
      ).rejects.toThrow("16 MiB");
      expect(
        JSON.parse(await sessions.profiles(body({ action: "list" }))).ok,
      ).toBe(true);
      const abandoned = sessions.profiles(
        body({ action: "list", delay: 1000 }),
      );
      sessions.dispose();
      await expect(abandoned).rejects.toThrow("outcome may be unknown");
    } finally {
      await close();
    }
  });

  test("same-ID profile edits retire tabs and monitors without interrupting accepted work", async () => {
    const { sessions, close } = await fixture();
    const connection = crypto.randomUUID();
    const selected = bridgeContext({ connection, database: "data" });
    const other = bridgeContext({
      connection: crypto.randomUUID(),
      database: "data",
    });
    const tab = crypto.randomUUID(),
      peer = crypto.randomUUID();
    const save = () =>
      body({
        action: "save",
        revision: 0,
        profile: { id: connection, config: { address: "new-server:6432" } },
        delay: 80,
      });
    try {
      const oldTab = JSON.parse(await sessions.request(tab, body(), selected));
      const oldMonitor = JSON.parse(await sessions.monitor(body(), selected));
      const peerPid = JSON.parse(
        await sessions.request(peer, body(), other),
      ).pid;
      const active = sessions.request(tab, body({ delay: 40 }), selected);
      await expect(sessions.profiles(save())).rejects.toThrow("busy");
      await expect(
        sessions.profiles(
          body({ action: "remove", revision: 0, id: connection }),
        ),
      ).rejects.toThrow("busy");
      await active;
      expect(
        JSON.parse(await sessions.request(tab, body(), selected)).pid,
      ).toBe(oldTab.pid);
      const saving = sessions.profiles(save());
      const accepted = sessions.request(tab, body({ delay: 200 }), selected);
      const acceptedMonitor = sessions.monitor(body({ delay: 200 }), selected);
      await saving;
      await expect(sessions.request(tab, body(), selected)).rejects.toThrow(
        "profile changed",
      );
      await expect(sessions.monitor(body(), selected)).rejects.toThrow(
        "profile changed",
      );
      expect(JSON.parse(await accepted).pid).toBe(oldTab.pid);
      expect(JSON.parse(await acceptedMonitor).pid).toBe(oldMonitor.pid);
      expect(
        JSON.parse(await sessions.request(tab, body(), selected)).pid,
      ).not.toBe(oldTab.pid);
      expect(JSON.parse(await sessions.monitor(body(), selected)).pid).not.toBe(
        oldMonitor.pid,
      );
      expect(JSON.parse(await sessions.request(peer, body(), other)).pid).toBe(
        peerPid,
      );
    } finally {
      await close();
    }
  });
}
