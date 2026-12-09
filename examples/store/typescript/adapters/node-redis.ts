// udb:owned b8c40a3ba7c5aba3 — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
// The node-redis adapter: `npm install redis`. This file is yours; change it as you like.
// Usage:
//   import { createClient as redis } from "redis";
//   const db = await createClient(nodeRedis(await redis({ url }).connect()));
import type { RedisAdapter } from "../runtime/kv.ts";

/** What this adapter uses of a connected node-redis client. */
interface Client {
  sendCommand(args: string[]): Promise<unknown>;
  multi(): Multi;
  quit(): Promise<unknown>;
}
interface Multi {
  addCommand(args: string[]): Multi;
  exec(): Promise<unknown[]>;
}

/** One connected node-redis client: `await createClient({ url }).connect()`. */
export function nodeRedis(client: Client): RedisAdapter {
  return {
    command: (args) => client.sendCommand(args),
    multi(commands) {
      const multi = client.multi();
      for (const command of commands) multi.addCommand(command);
      return multi.exec();
    },
    close() {
      void client.quit();
    },
  };
}
