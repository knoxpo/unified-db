# Search, vectors and edges

Full-text search, JSON indexes, vector similarity and graph traversal all run on PostgreSQL's own features: a GIN index on a `tsvector`, an expression index, the pgvector extension, and a recursive query. This page shows the index each attribute creates and the query a client sends.

The store's `Product` model uses all three kinds of index:

```udb
model Product in store {
  id          Int        @id
  name        Text
  description Text
  specs       Specs
  embedding   Vector(3)?
  // …
  @@map("products")
  @@jsonIndex(specs, "$.weightG", type: Int, name: "products_weight")
  @@search(name: "product_text", fields: [name: 2.0, description], analyzer: "english_v1")
  @@vectorIndex(embedding, metric: cosine, name: "products_embedding")
}
```

Each of these indexes is on an expression or uses a method other than B-tree. PostgreSQL rewrites such definitions when it stores them, so a push also writes the definition as the index's comment and compares that on the next push. An index whose definition changed is dropped and created again; nothing else on the table is touched.

## Full-text search

`@@search` is a GIN index on a weighted `tsvector` expression over the listed fields:

```sql
CREATE INDEX "product_text" ON "public"."products" USING gin ((
  setweight(to_tsvector('english', coalesce("description", '')), 'B') ||
  setweight(to_tsvector('english', coalesce("name", '')), 'A')
))
```

- **Analyzer.** `analyzer: "english_v1"` names the PostgreSQL text search configuration `english`: the name before `_v` and a number. The default, `unicode_v1`, is PostgreSQL's `simple`: lowercased words, no stemming, no stop words. A configuration the server does not have is refused by PostgreSQL at push.
- **Weights.** The distinct weights of the fields, highest first, become the classes `A` to `D`. `name: 2.0` is class `A` and `description`, at the default weight, is class `B`. More than four distinct weights are refused: PostgreSQL has four classes.
- **A null field** counts as empty text, through `coalesce`.

There is no stored `tsvector` column. The index is on the expression, and the query repeats the expression so the planner can use the index.

### The query

::tabs client

::tab TypeScript

```ts
const hits = await db.product.search("product_text", "hammer or bolt", 5);
hits.map((hit) => hit.record.name); // hit.score is the rank
```

::tab Go

```go
hits, err := db.Product.Search(ctx, "product_text", "hammer or bolt", 5)
// hits[i].Record.Name
```

::end-tabs

The TypeScript client sends one statement of this shape:

```sql
SELECT ts_rank('{0,0,0.5,1}', (<the indexed expression>), q)::float8 AS "__score", t.*
FROM "public"."products" t, websearch_to_tsquery('english', $1) q
WHERE (<the indexed expression>) @@ q
ORDER BY 1 DESC, "id" LIMIT $2
```

- The query text is PostgreSQL's web search syntax: words, `"phrases"`, `or`, `-word`.
- Rows are ranked with `ts_rank`. The field weights are passed to it scaled so the highest is 1; here `name` counts 1 and `description` 0.5.
- Ties are broken by primary key.

The store prints

```text
search: Steel bolt M6, Claw hammer
```

### What PostgreSQL does not take

The schema language describes search settings that other engines have. On PostgreSQL these are refused when the schema is checked, not approximated:

- `k1` and `b`: ``PostgreSQL has no BM25 ranking; remove k1 and b``. Ranking is `ts_rank`.
- Stop words: they belong to the text search configuration.
- Typo tolerance, prefix search, ranking rules, distinct, snippets and sort settings.

Facets are accepted: a facet is a `GROUP BY` at query time and needs nothing from the index.

## JSON indexes

`@@jsonIndex(specs, "$.weightG", type: Int, name: "products_weight")` is a B-tree index on one value inside a JSON column, extracted with the SQL/JSON function `JSON_VALUE`:

```sql
CREATE INDEX "products_weight" ON "public"."products"
  USING btree ((JSON_VALUE("specs", '$.weightG' RETURNING bigint)))
```

The `type` is mapped as a column type would be: `Int` is `bigint`, `Text` is `text`, and so on. The path is written as a string literal.

## Vectors

PostgreSQL has no built-in vector type. A `Vector(n)` column is `vector(n)` of the pgvector extension, and a schema with one makes the push run `CREATE EXTENSION IF NOT EXISTS "vector"` first. On a server without pgvector PostgreSQL refuses, and nothing is applied. [`udb info`](/docs/postgresql) says whether the extension is available.

`n` is 1 to 16000. `@@vectorIndex` is an HNSW index with the operator class of its metric:

```sql
CREATE INDEX "products_embedding" ON "public"."products" USING hnsw ("embedding" vector_cosine_ops)
```

| `metric` | Operator class | Query operator | Distance returned |
| --- | --- | --- | --- |
| `cosine` | `vector_cosine_ops` | `<=>` | cosine distance |
| `l2` | `vector_l2_ops` | `<->` | Euclidean distance |
| `ip` | `vector_ip_ops` | `<#>` | negative inner product |

pgvector's HNSW index has its own limit on dimensions and refuses a wider column itself. Changing the metric rebuilds the index and nothing else.

### The query

::tabs client

::tab TypeScript

```ts
const near = await db.product.nearest("embedding", [1, 0, 0], { limit: 2 });
near.map((hit) => `${hit.record.name} ${hit.distance.toFixed(3)}`);
```

::tab Go

```go
near, err := db.Product.Nearest(ctx, store.ProductCols.Embedding, store.Vector{1, 0, 0}, store.Cosine, 2, store.Cond{})
```

::end-tabs

```sql
SELECT (t0."embedding" <=> $1::vector) AS "__distance", t0.* FROM "public"."products" AS t0
WHERE t0."embedding" IS NOT NULL
ORDER BY 1 LIMIT 2
```

- The vector travels as a parameter. A vector of the wrong length is refused.
- A row without a vector is never returned.
- A `where` filter is added to the same statement.
- The query uses the index only when its metric is the index's metric. PostgreSQL decides; `udb` does not check.

The store prints the two nearest products and their cosine distances:

```text
nearest: Steel bolt M6 0.000, Wood screw 4x40 0.006
```

## Edges and traversal

An edge model is an ordinary table: its two `@edge` ends are foreign keys, and any other field is a column.

```udb
model Follows in store {
  followerId Int       @map("follower")
  followeeId Int       @map("followee")
  since      Timestamp @default(now())
  follower   Customer  @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee   Customer  @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)

  @@id([followerId, followeeId])
  @@map("follows")
}
```

```sql
CREATE TABLE "public"."follows" (
  "follower" bigint NOT NULL,
  "followee" bigint NOT NULL,
  "since" timestamp with time zone NOT NULL DEFAULT now(),
  PRIMARY KEY ("follower", "followee")
);
ALTER TABLE "public"."follows" ADD CONSTRAINT "follows_follower_fkey"
  FOREIGN KEY ("follower") REFERENCES "public"."customers" ("id") ON DELETE CASCADE;
ALTER TABLE "public"."follows" ADD CONSTRAINT "follows_followee_fkey"
  FOREIGN KEY ("followee") REFERENCES "public"."customers" ("id") ON DELETE CASCADE;
```

A traversal field such as `following Customer[] @edge(Follows.followee)` on `Customer` adds nothing to the database. It gives the clients a method that walks the edge table.

PostgreSQL has no graph storage here. A traversal is one recursive query over the edge table:

```sql
WITH RECURSIVE reach(k0, depth) AS (
  SELECT e."followee", 1 FROM "public"."follows" e
  WHERE (e."follower") = ($1) AND $2 >= 1
  UNION
  SELECT e."followee", r.depth + 1 FROM "public"."follows" e
  JOIN reach r ON (e."follower") = (r.k0)
  WHERE r.depth < $2
)
SELECT t.* FROM "public"."customers" t
JOIN (SELECT k0, min(depth) AS depth FROM reach GROUP BY k0) r
  ON (t."id") = (r.k0)
WHERE (r.k0) <> ($1)
ORDER BY r.depth, t."id"
```

::tabs client

::tab TypeScript

```ts
await db.customer.reach.following([1], { hops: 2 }); // Bob, Cy
await db.customer.reach.followers([3], { hops: 2 }); // Bob, Ann
```

::tab Go

```go
reached, err := db.ReachCustomerFollowing(ctx, 1, 2)
```

::end-tabs

- **Nearest first.** Records come back ordered by how many steps away they are, then by primary key. A record reached by two paths appears once, at its shortest distance.
- **At most eight hops** when both ends of the edge are one model, as in `Follows` and `Pairs`. The start record is never returned.
- **One hop between two models.** `Wishes` joins `Customer` to `Product`, so a second step has nowhere to go; the clients refuse `hops: 2` before sending anything. The store prints `wishlist 2 steps refused: true`.
- **Either direction.** `following` walks the edge from `from` to `to`; `followers`, declared with the other end, walks it backwards.
- **Indexes.** The walk filters the edge table on its `from` columns, which the primary key `(follower, followee)` serves. The backward walk filters on the `to` columns; add an `@@index` on them to an edge table that is walked backwards at any size. `udb` does not add one for you.
- An edge model's own columns are read like any model's: `db.supplies.findMany({ where: { productId: 1 } })`.

PostgreSQL 19.0 was checked for SQL property graphs on 2026-12-08: `CREATE PROPERTY GRAPH` and `GRAPH_TABLE` were answered with a syntax error. Traversal is a recursive query on every supported version.

## Limits

- Search is `ts_rank` over a GIN index. There is no BM25, typo tolerance or prefix search on PostgreSQL.
- Under [access rules](/docs/postgresql/access-rules) with `rules "client"` or `"both"`, the TypeScript client refuses `search` inside `as`: it cannot apply a role's rules to that statement itself. The error says to run it outside `as`. With the default `rules "database"` it runs, and PostgreSQL's policies apply.
- With `@@shard`, the TypeScript client does not scope `search`, `nearest` or traversals to one shard key, and the Go client does not scope `Nearest`.
- With read routing, the Go client keeps `Search`, `Nearest` and traversals on the primary. See [Replication](/docs/postgresql/replication).
- No test in the repository measures these indexes at real data sizes.
