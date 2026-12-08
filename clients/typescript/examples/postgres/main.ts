// Run: DATABASE_URL=postgres://... node main.ts   (after the two commands in README.md)
import { connect } from "unified-db-client/pg";
import { SCHEMA, UnifiedDb } from "./unified_db.ts";

const url = process.env.DATABASE_URL;
if (!url) throw new Error("set DATABASE_URL");
const db = new UnifiedDb(await connect(url, SCHEMA));
const show = (label: string, value: unknown) =>
  console.log(label, JSON.stringify(value, (_key, v) => (typeof v === "bigint" ? Number(v) : v)));

try {
  // Start clean so the example can run twice.
  await db.user.deleteMany({});

  // Nested create: a user and two posts in one transaction. id, role and createdAt are defaults.
  const ann = await db.user.create({
    data: {
      email: "ann@example.com",
      name: "Ann",
      role: "ADMIN",
      posts: {
        create: [
          { id: 1, title: "Postgres as a graph store", body: "Recursive queries walk edges.", meta: { tags: ["graph"], minutes: 4 }, embedding: [1, 0, 0] },
          { id: 2, title: "Typed JSON columns", body: "The database checks the shape.", meta: { tags: ["json"], minutes: 9, featured: true }, embedding: [0, 1, 0] },
        ],
      },
    },
    include: { posts: { orderBy: { id: "asc" } } },
  });
  show("created", { name: ann.name, role: ann.role, posts: ann.posts?.map((p) => p.title) });
  const bob = await db.user.create({ data: { email: "bob@example.com", name: "Bob" } });
  const cy = await db.user.create({ data: { email: "cy@example.com", name: "Cy" } });
  await db.post.create({
    data: { id: 3, title: "Vector search basics", body: "Nearest neighbors by cosine distance.", meta: { tags: ["vector"], minutes: 6 }, embedding: [0.9, 0.1, 0], author: { connect: { id: bob.id } } },
  });

  // Relation filter, ordering, include.
  const authors = await db.user.findMany({ where: { posts: { some: { views: { gte: 0 } } } }, orderBy: { name: "asc" }, include: { posts: true } });
  show("authors", authors.map((u) => [u.name, u.posts?.length]));

  // Filter inside typed JSON, and an aggregate.
  const long = await db.post.findMany({ where: { meta: { member: { minutes: { gte: 6 } } } }, orderBy: { id: "asc" } });
  show("six minutes or more", long.map((p) => p.title));
  await db.post.updateMany({ where: { authorId: ann.id }, data: { views: 10 } });
  show("views", await db.post.aggregate({ count: true, sum: ["views"] }));

  // The database refuses JSON without the declared shape.
  const refused = await db.post
    .create({ data: { id: 9, title: "bad", body: "bad", authorId: ann.id, meta: { tags: [], minutes: 0 } } })
    .then(() => "accepted", (error) => error.code);
  show("minutes 0 is", refused);

  // Full-text search: PostgreSQL web search syntax, ranked.
  show("search", (await db.post.search("post_text", "graph or vector", 5)).map((hit) => hit.record.title));

  // Graph: Ann -> Bob -> Cy. Who can Ann reach in two hops?
  await db.follows.createMany({ data: [{ followerId: ann.id, followeeId: bob.id }, { followerId: bob.id, followeeId: cy.id }] });
  show("reach in 2 hops", (await db.follows.traverse<{ name: string }>([ann.id], { hops: 2 })).map((u) => u.name));

  // Vectors: nearest posts to a query embedding, optionally filtered.
  const near = await db.post.nearest("embedding", [1, 0, 0], { limit: 2 });
  show("nearest", near.map((hit) => [hit.record.title, Number(hit.distance.toFixed(3))]));

  // A transaction rolls back as a whole.
  await db
    .transaction(async (tx) => {
      await tx.post.update({ where: { id: 1 }, data: { views: 999 } });
      throw new Error("changed my mind");
    })
    .catch(() => {});
  show("views after rollback", (await db.post.findUnique({ where: { id: 1 } }))?.views);
} finally {
  db.close();
}
