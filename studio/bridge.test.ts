import {
  afterAll,
  afterEach,
  beforeAll,
  expect,
  setSystemTime,
  test,
} from "bun:test";
import { chmod, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { BridgeSessions } from "./bridge";

let directory: string;
let bridge: string;
const brokers: BridgeSessions[] = [];
beforeAll(async () => {
  directory = await mkdtemp(join(tmpdir(), "unified-studio-bridge-"));
  bridge = join(directory, "fake-bridge");
  await Bun.write(
    bridge,
    `#!${process.execPath}
if (Bun.argv[2] !== "_studio-session" || Bun.argv[3] !== "test-client") process.exit(90);
const decoder = new TextDecoder();
let buffered = "", sequence = 0, keepalives = 0;
for await (const chunk of Bun.stdin.stream()) {
  buffered += decoder.decode(chunk, {stream:true});
  let end;
  while ((end = buffered.indexOf("\\n")) >= 0) {
    const frame = buffered.slice(0, end);
    const request = JSON.parse(frame);
    buffered = buffered.slice(end + 1);
    sequence++;
    if (request.delay) await Bun.sleep(request.delay);
    if (request.action === "crash") process.exit(0);
    if (request.action === "invalid") { console.log("invalid-json"); continue; }
    if (request.action === "huge") { await Bun.write(Bun.stdout, "x".repeat(16*1024*1024+1)); continue; }
    if (request.action === "partial") { await Bun.write(Bun.stdout, '{"request_id":'); process.exit(0); }
    if (request.action === "utf8") { await Bun.write(Bun.stdout, new Uint8Array([255,10])); continue; }
    if (request.action === "native") keepalives++;
    const id = request.action === "mismatch" ? "wrong-id" : request.request_id;
    const response = JSON.stringify({request_id:id,pid:process.pid,sequence,keepalives,action:request.action,body:buffered,frame:request.action === "raw" ? frame : null});
    if (request.action === "exact") await Bun.write(Bun.stdout, '  '+response+'  \\n');
    else if (request.action === "split") {
      for (const part of [response.slice(0,5),response.slice(5)+"\\n"]) {
        await Bun.write(Bun.stdout,part); await Bun.sleep(5);
      }
    } else console.log(response);
  }
}
`,
  );
  await chmod(bridge, 0o700);
});
afterEach(() => {
  for (const broker of brokers) broker.dispose();
  brokers.length = 0;
  setSystemTime();
});
afterAll(async () => {
  await rm(directory, { recursive: true, force: true });
});

function broker() {
  const result = new BridgeSessions({
    bridge,
    client: "test-client",
    workingDirectory: directory,
  });
  brokers.push(result);
  return result;
}
function body(action = "echo", extra = {}) {
  return JSON.stringify({ request_id: crypto.randomUUID(), action, ...extra });
}
const tab = () => crypto.randomUUID();
function maintain(sessions: BridgeSessions) {
  (sessions as unknown as { maintain: () => void }).maintain();
}

test("tabs own distinct native processes and serialize requests without pipelining", async () => {
  const sessions = broker();
  const first = tab();
  const second = tab();
  const pending = [
    sessions.request(first, body("echo", { delay: 30 })),
    sessions.request(first, body("split")),
    sessions.request(first, body()),
  ];
  const other = JSON.parse(await sessions.request(second, body()));
  const responses = (await Promise.all(pending)).map((raw) => JSON.parse(raw));
  expect(responses.map((response) => response.sequence)).toEqual([1, 2, 3]);
  expect(new Set(responses.map((response) => response.pid)).size).toBe(1);
  expect(responses[0].pid).not.toBe(other.pid);
  expect(responses.every((response) => response.body === "")).toBe(true);
});

test("response bytes survive chunked frames and surrounding JSON whitespace", async () => {
  const sessions = broker();
  const id = tab();
  const raw = await sessions.request(id, body("exact"));
  expect(raw.startsWith("  {")).toBe(true);
  expect(raw.endsWith("}  ")).toBe(true);
  expect(JSON.parse(await sessions.request(id, body("split"))).sequence).toBe(
    2,
  );
});

test("multiline request framing retains exact core integers and decimals", async () => {
  const sessions = broker();
  const request = `{
    "request_id":"${crypto.randomUUID()}","action":"raw",
    "integer":9007199254740993,
    "decimal":{"coefficient":170141183460469231731687303715884105727,"scale":38}
  }`;
  const response = JSON.parse(await sessions.request(tab(), request));
  expect(response.frame).toContain("9007199254740993");
  expect(response.frame).toContain("170141183460469231731687303715884105727");
  expect(response.frame).not.toContain("\n");
});

test("request validation and four-request capacity reject without submitting", async () => {
  const sessions = broker();
  const id = tab();
  await expect(sessions.request("not-a-tab", body())).rejects.toThrow("UUID");
  await expect(sessions.request(id, "{}")).rejects.toThrow("request_id");
  await expect(
    sessions.request(id, '{"request_id":"a","request_id":"b"}'),
  ).rejects.toThrow();
  await expect(
    sessions.request(
      id,
      body("echo", { padding: "x".repeat(16 * 1024 * 1024) }),
    ),
  ).rejects.toThrow("16 MiB");
  const request = body("echo", { delay: 40 });
  const first = sessions.request(id, request);
  await expect(sessions.request(id, request)).rejects.toThrow(
    "already pending",
  );
  const pending = [
    first,
    ...Array.from({ length: 3 }, () => sessions.request(id, body())),
  ];
  await expect(sessions.request(id, body())).rejects.toThrow("busy");
  await Promise.all(pending);
  expect(JSON.parse(await sessions.request(id, body())).sequence).toBe(5);
});

test("the input frame budget includes its newline terminator", async () => {
  const sessions = broker();
  const id = tab();
  const base = body("echo", { padding: "" });
  const padding = "x".repeat(16 * 1024 * 1024 - Buffer.byteLength(base));
  const full = base.replace('"padding":""', `"padding":"${padding}"`);
  expect(Buffer.byteLength(full)).toBe(16 * 1024 * 1024);
  await expect(sessions.request(id, full)).rejects.toThrow("16 MiB");
  expect(
    JSON.parse(await sessions.request(id, full.slice(0, -3) + '"}')).sequence,
  ).toBe(1);
});

test("sixteen user tabs are bounded separately from shared monitor", async () => {
  const sessions = broker();
  await Promise.all(
    Array.from({ length: 16 }, () => sessions.request(tab(), body())),
  );
  const monitor = JSON.parse(await sessions.request("monitor", body()));
  expect(JSON.parse(await sessions.request("monitor", body())).pid).toBe(
    monitor.pid,
  );
  await expect(sessions.request(tab(), body())).rejects.toThrow(
    "16 active tabs",
  );
});

for (const failure of [
  "mismatch",
  "invalid",
  "huge",
  "crash",
  "partial",
  "utf8",
]) {
  test(`${failure} poisons connection and rejects all waiting requests without retries`, async () => {
    const sessions = broker();
    const id = tab();
    const requests = [
      sessions.request(id, body(failure, { delay: 20 })),
      sessions.request(id, body()),
    ];
    const results = await Promise.allSettled(requests);
    for (const result of results) {
      expect(result.status).toBe("rejected");
      if (result.status === "rejected") {
        expect(result.reason.message).toContain("Outcome may be unknown");
        expect(result.reason.message).toContain("Request ID:");
      }
    }
    await expect(sessions.request(id, body())).rejects.toThrow(
      "Outcome may be unknown",
    );
    expect(JSON.parse(await sessions.request(tab(), body())).sequence).toBe(1);
  });
}

test("idle keepalives retain connection but do not prevent user expiry", async () => {
  const sessions = broker();
  const id = tab();
  const initial = JSON.parse(await sessions.request(id, body()));
  const now = Date.now();
  setSystemTime(now + 11_000);
  maintain(sessions);
  const withKeepalive = JSON.parse(await sessions.request(id, body()));
  expect(withKeepalive.pid).toBe(initial.pid);
  expect(withKeepalive.keepalives).toBe(1);
  setSystemTime(now + 71_000);
  maintain(sessions);
  setSystemTime(now + 77_000);
  maintain(sessions);
  const renewed = JSON.parse(await sessions.request(id, body()));
  expect(renewed.pid).not.toBe(initial.pid);
  expect(renewed.sequence).toBe(1);
});

test("idle monitors expire without keeping an abandoned database context alive and dispose stops pending requests", async () => {
  const sessions = broker();
  const initial = JSON.parse(await sessions.request("monitor", body()));
  setSystemTime(Date.now() + 70_000);
  maintain(sessions);
  expect(JSON.parse(await sessions.request("monitor", body())).pid).not.toBe(
    initial.pid,
  );
  const pending = sessions.request(tab(), body("echo", { delay: 1000 }));
  sessions.dispose();
  await expect(pending).rejects.toThrow("Outcome may be unknown");
  await expect(sessions.request(tab(), body())).rejects.toThrow("stopped");
  sessions.dispose();
});

test("in-flight user work is not expired and restarts its idle window on completion", async () => {
  const sessions = broker();
  const id = tab();
  const initial = JSON.parse(await sessions.request(id, body()));
  const pending = sessions.request(id, body("echo", { delay: 30 }));
  setSystemTime(Date.now() + 70_000);
  maintain(sessions);
  expect(JSON.parse(await pending).pid).toBe(initial.pid);
  expect(JSON.parse(await sessions.request(id, body())).pid).toBe(initial.pid);
});

test("explicit reconnect replaces a poisoned tab without replay and keeps other tabs", async () => {
  const sessions = broker(),
    first = tab(),
    second = tab();
  const old = JSON.parse(await sessions.request(first, body()));
  const peer = JSON.parse(await sessions.request(second, body()));
  const failed = body("crash");
  await expect(sessions.request(first, failed)).rejects.toThrow(
    "Outcome may be unknown",
  );
  sessions.reconnect(first);
  const fresh = JSON.parse(await sessions.request(first, body()));
  expect(fresh.pid).not.toBe(old.pid);
  expect(fresh.sequence).toBe(1);
  expect(JSON.parse(await sessions.request(second, body())).pid).toBe(peer.pid);
});

test("reconnect does not interrupt pending requests or replace a healthy shared monitor", async () => {
  const sessions = broker(),
    id = tab();
  const monitor = JSON.parse(await sessions.request("monitor", body()));
  const pending = sessions.request(id, body("echo", { delay: 80 }));
  expect(() => sessions.reconnect(id)).toThrow("pending requests");
  await pending;
  sessions.reconnect(id);
  expect(JSON.parse(await sessions.request("monitor", body())).pid).toBe(
    monitor.pid,
  );
  expect(() => sessions.reconnect("monitor")).toThrow("UUID");
});

test("reconnecting a tab releases a poisoned monitor so statistics can recover", async () => {
  const sessions = broker(),
    id = tab();
  const monitor = JSON.parse(await sessions.request("monitor", body()));
  await expect(sessions.request("monitor", body("crash"))).rejects.toThrow();
  sessions.reconnect(id);
  const fresh = JSON.parse(await sessions.request("monitor", body()));
  expect(fresh.pid).not.toBe(monitor.pid);
  expect(fresh.sequence).toBe(1);
});
