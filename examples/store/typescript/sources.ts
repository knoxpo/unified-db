// The three datasources of the store together: accounts in PostgreSQL 17 (identity), the
// store in PostgreSQL 19 and tasks and caches in Redis 8. main.ts shows the store in depth;
// this shows one program reaching all three. They are separate databases: no transaction
// spans two, and a row of one refers to another's only by a plain column. An action is
// the one call that uses two: it runs in the store and then writes Redis.
// Run: IDENTITY_DATABASE_URL=... STORE_DATABASE_URL=... TASKS_REDIS_URL=... node sources.ts
import { createClient as redis } from "redis";
import { nodePostgres } from "./adapters/node-postgres.ts";
import { nodeRedis } from "./adapters/node-redis.ts";
import { createClient } from "./unified_db.ts";
import { signIn, signOut } from "./unified_db_store.ts";

const env = (name: string) => {
  const value = process.env[name];
  if (!value) throw new Error(`set ${name}`);
  return value;
};
// One adapter per datasource, by the names the schema gives them.
const { identity, store, tasks, close } = await createClient({
  identity: nodePostgres(env("IDENTITY_DATABASE_URL")),
  store: nodePostgres(env("STORE_DATABASE_URL")),
  tasks: nodeRedis(await redis({ url: env("TASKS_REDIS_URL") }).connect()),
});

const show = (label: string, ...values: unknown[]) => console.log(`${label}: ${values.map(String).join(", ")}`);
const refused = (work: Promise<unknown>) => work.then(() => false, () => true);

try {
  // Start clean so the example can run again.
  await identity.account.deleteMany();
  await store.customer.deleteMany({ where: { id: 900 } });
  await tasks.task.delete("task-1");
  await tasks.sessionCache.delete("t-zed");
  await tasks.sessionCache.delete("t-zed-2");
  await tasks.productCache.delete(1);
  await tasks.rateLimit.delete("zed");

  // store: a customer. identity: the account that signs in as that customer. The link is
  // the customer's id in a plain column, followed by the program.
  await store.customer.create({ data: { id: 900, email: "zed@example.com", name: "Zed", address: { street: "1 Main St", city: "Springfield", country: "XX" } } });
  const account = await identity.account.create({ data: { email: "zed@example.com", customerId: 900 } });
  const customer = await store.customer.findUnique({ where: { id: account.customerId } });
  show("account", account.email, `customer ${customer?.name}`);
  await identity.login.create({ data: { accountId: account.id, method: "password", secretHash: "argon2id$example" } });
  show("logins", await identity.login.count({ where: { accountId: account.id } }));
  // PostgreSQL keeps one login per method for an account.
  show("second password refused", await refused(identity.login.create({ data: { accountId: account.id, method: "password", secretHash: "x" } })));

  // tasks: a session that expires, found by its token alone.
  await tasks.sessionCache.set({ token: "t-zed", customerId: 900 });
  show("session", (await tasks.sessionCache.get("t-zed"))?.customerId);
  const left = await tasks.sessionCache.ttl("t-zed");
  show("session expires", typeof left === "number" && left > 0 && left <= 1800);

  // An action reaches two datasources in one call: it reads the customer in the store and
  // queues the session, which is written to Redis once the store has committed. The two are
  // not one transaction; an action that raises writes neither.
  const signedIn = await signIn(store, { customerId: 900, token: "t-zed-2" });
  show("signed in", signedIn?.name, (await tasks.sessionCache.get("t-zed-2"))?.customerId);
  await signOut(store, { token: "t-zed-2" });
  show("signed out", await tasks.sessionCache.get("t-zed-2"));
  show("unknown customer refused", await refused(signIn(store, { customerId: 901, token: "t-nobody" })), await tasks.sessionCache.get("t-nobody"));

  // A background task: kept until it is deleted, and a write replaces the whole row.
  await tasks.task.set({ id: "task-1", kind: "email", status: "queued", payload: { to: account.email }, attempts: 0 });
  const queued = await tasks.task.get("task-1");
  show("task", queued?.kind, queued?.status, (queued?.payload as { to: string }).to);
  await tasks.task.set({ id: "task-1", kind: "email", status: "done", payload: { to: account.email }, attempts: 1 });
  show("task after work", (await tasks.task.get("task-1"))?.status, (await tasks.task.ttl("task-1")) === null ? "kept" : "expires");
  // Nothing in Redis checks an enum, so the client does before it sends.
  show("unknown task kind refused", await refused(tasks.task.set({ id: "task-2", kind: "fax" as never, status: "queued", payload: null, attempts: 0 })));

  // A cached product, and a request counter; `expire` changes one row's time.
  await tasks.productCache.set({ productId: 1, name: "Steel bolt M6", price: 25, tags: ["m6", "steel"] });
  const cached = await tasks.productCache.get(1);
  show("product cache", cached?.name, cached?.price, cached?.tags.join("+"));
  await tasks.rateLimit.set({ client: "zed", hits: 1 });
  await tasks.rateLimit.set({ client: "zed", hits: ((await tasks.rateLimit.get("zed"))?.hits ?? 0n) + 1n });
  show("rate", (await tasks.rateLimit.get("zed"))?.hits);
  await tasks.rateLimit.expire("zed", null);
  show("rate kept for good", (await tasks.rateLimit.ttl("zed")) === null);
  show("rate deleted", await tasks.rateLimit.delete("zed"), await tasks.rateLimit.get("zed"));
} finally {
  close();
}
