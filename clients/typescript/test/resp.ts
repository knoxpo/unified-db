// A Redis connection for the tests, so they need no package: RESP2 over a socket, one
// command at a time. An application uses an adapter from ../adapters over a real client.
import { connect } from "node:net";
import type { RedisAdapter } from "../runtime/kv.ts";

/** One reply from the front of `data`, and where the next begins; nothing while it is incomplete. */
function read(data: Buffer, at: number): [unknown, number] | undefined {
  const end = data.indexOf("\r\n", at);
  if (end < 0) return undefined;
  const line = data.toString("utf8", at + 1, end);
  switch (String.fromCharCode(data[at])) {
    case "+":
      return [line, end + 2];
    case "-":
      return [new Error(line), end + 2];
    case ":":
      return [Number(line), end + 2];
    case "$": {
      const length = Number(line);
      if (length < 0) return [null, end + 2];
      if (data.length < end + 2 + length + 2) return undefined;
      return [data.toString("utf8", end + 2, end + 2 + length), end + 4 + length];
    }
    default: {
      const items: unknown[] = [];
      let next = end + 2;
      for (let i = 0; i < Number(line); i++) {
        const item = read(data, next);
        if (!item) return undefined;
        items.push(item[0]);
        next = item[1];
      }
      return [Number(line) < 0 ? null : items, next];
    }
  }
}

/** A connection to `redis://host:port/database`, without a password. */
export async function resp(url: string): Promise<RedisAdapter> {
  const at = new URL(url);
  const socket = connect(Number(at.port || 6379), at.hostname);
  await new Promise<void>((resolve, reject) => socket.once("connect", resolve).once("error", reject));
  let held = Buffer.alloc(0);
  const waiting: ((reply: unknown) => void)[] = [];
  socket.on("data", (chunk: Buffer) => {
    held = Buffer.concat([held, chunk]);
    for (let reply = read(held, 0); reply; reply = read(held, 0)) {
      held = held.subarray(reply[1]);
      waiting.shift()?.(reply[0]);
    }
  });
  const command = (args: string[]) =>
    new Promise<unknown>((resolve, reject) => {
      waiting.push((reply) => (reply instanceof Error ? reject(reply) : resolve(reply)));
      socket.write(`*${args.length}\r\n${args.map((arg) => `$${Buffer.byteLength(arg)}\r\n${arg}\r\n`).join("")}`);
    });
  const database = at.pathname.slice(1);
  if (database) await command(["SELECT", database]);
  return {
    command,
    async multi(commands) {
      await command(["MULTI"]);
      for (const one of commands) await command(one);
      return (await command(["EXEC"])) as unknown[];
    },
    close: () => void socket.end(),
  };
}
