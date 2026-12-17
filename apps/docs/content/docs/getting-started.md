# Getting started

Write a first schema, check it, push it to PostgreSQL and Redis, generate a client and call it. The schema is a small piece of `examples/store`; every command and output on this page was run with the `udb` in this repository.

You need `udb` on your `PATH` ([installation](/docs/installation)), a PostgreSQL 17 server and a Redis 8 server.

## Start the servers

Any PostgreSQL 17 or later and Redis 7 or later will do. With Docker:

```sh
docker run -d --name shop-pg -e POSTGRES_PASSWORD=example -p 127.0.0.1:55481:5432 postgres:17-alpine
docker run -d --name shop-redis -p 127.0.0.1:55482:6379 redis:8
```

## Set the URLs

Connection URLs come from the environment. The schema names the variables; nothing writes the URLs to a file.

```sh
export STORE_DATABASE_URL=postgres://postgres:example@127.0.0.1:55481/postgres
export TASKS_REDIS_URL=redis://127.0.0.1:55482
```

## Write the schema

Make a directory and save this as `schema.udb`. A command that is given no file uses `schema.udb` (or `udb/schema.udb`) of the directory it runs in.

```udb
datasource store {
  provider "postgresql"
  version  "17"
  url      env("STORE_DATABASE_URL")
}

datasource tasks {
  provider "redis"
  version  "8"
  url      env("TASKS_REDIS_URL")
}

// A category tree: each category may have a parent.
model Category in store {
  id       Int        @id
  name     Text
  parentId Int?       @map("parent_id")
  parent   Category?  @relation("tree", fields: [parentId], references: [id], onDelete: SetNull)
  children Category[] @relation("tree")
  products Product[]

  @@map("categories")
  @@index([parentId], name: "categories_parent")
}

// Prices are whole cents.
model Product in store {
  id         Int      @id
  categoryId Int      @map("category_id")
  sku        Text     @unique
  name       Text
  price      Int
  stock      Int
  category   Category @relation(fields: [categoryId], references: [id], onDelete: Restrict)

  @@map("products")
  @@check("price >= 0 AND stock >= 0")
  @@index([categoryId], name: "products_category")
}

// A product as last shown, rebuilt from the store after five minutes.
model ProductCache in tasks {
  productId Int    @id
  name      Text
  price     Int
  tags      Text[]

  @@map("product")
  @@ttl(300)
}

// Adds stock. A non-positive amount is refused.
@procedure
fn restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise("restock amount must be positive")
  }
  update(Product, { id: productId }, (product) => { stock: product.stock + amount })
}

generator typescript {
  kind     "client"
  output   "./db"
  adapters "node-postgres, bun, node-redis"
}

generator go {
  kind        "client"
  output      "./store"
  package     "store"
  datasources "store"
}
```

What is in it:

- Two `datasource` blocks. Each model says where it lives with `in store` or `in tasks`. `version` lists the major versions the datasource may be applied to. See [datasources](/docs/language/datasources).
- Two tables in PostgreSQL with a relation, indexes and a check, and one model in Redis, stored as one hash per row and removed 300 seconds after its last write. See [models](/docs/language/models).
- A procedure, written in the schema language and compiled to PL/pgSQL. See [functions](/docs/language/functions).
- Two `generator` blocks: a TypeScript client of both datasources, and a Go client of `store`. Keep only the one you want.

## Validate

`validate` checks the file for every datasource and connects to nothing.

```sh
udb validate
```

```text
schema: schema.udb
schema.udb: valid for PostgreSQL, 2 tables
schema.udb: datasource tasks: valid for Redis, 1 models stored as keys
```

The first line, on standard error, says which file was found. A mistake is reported with its position and the command exits 1.

`udb format` rewrites the file with standard spacing, keeping comments.

## Diff

`diff` connects, compares, and prints what a push would run. It changes nothing.

```sh
udb diff
```

```text
-- datasource tasks (redis)
load the function library
record 1 models in udb:meta, format 1
CREATE TABLE "public"."categories" (
  "id" bigint NOT NULL,
  "name" text NOT NULL,
  "parent_id" bigint,
  PRIMARY KEY ("id")
);
CREATE TABLE "public"."products" (
  "id" bigint NOT NULL,
  "category_id" bigint NOT NULL,
  "sku" text NOT NULL,
  "name" text NOT NULL,
  "price" bigint NOT NULL,
  "stock" bigint NOT NULL,
  PRIMARY KEY ("id")
);
CREATE OR REPLACE PROCEDURE "public"."restock"("_v_productId" bigint, "_v_amount" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
BEGIN
  IF ("_v_amount" <= 0) THEN
    RAISE EXCEPTION USING MESSAGE = 'restock amount must be positive';
  END IF;
  UPDATE "public"."products" AS _t1 SET "stock" = (_t1."stock" + "_v_amount") WHERE (_t1."id" = "_v_productId");
END
$udb$;
COMMENT ON PROCEDURE "public"."restock"(bigint, bigint) IS 'udb:a5f17f7f:0374cd81';
CREATE INDEX "categories_parent" ON "public"."categories" ("parent_id");
CREATE INDEX "products_category" ON "public"."products" ("category_id");
CREATE UNIQUE INDEX "products_sku_key" ON "public"."products" ("sku");
ALTER TABLE "public"."products" ADD CONSTRAINT "products_chk_983c47f5" CHECK (price >= 0 AND stock >= 0);
ALTER TABLE "public"."categories" ADD CONSTRAINT "categories_parent_id_fkey" FOREIGN KEY ("parent_id") REFERENCES "public"."categories" ("id") ON DELETE SET NULL;
ALTER TABLE "public"."products" ADD CONSTRAINT "products_category_id_fkey" FOREIGN KEY ("category_id") REFERENCES "public"."categories" ("id") ON DELETE RESTRICT;
```

The Redis datasource has steps, not SQL: Redis has no catalog, so a push loads a function library into the server and records the models in the hash `udb:meta`.

## Push

```sh
udb push
```

```text
applied 10 statements
-- datasource tasks (redis)
applied 2 steps, removed 0 keys
```

The PostgreSQL datasource is pushed in one transaction and recorded, with the SQL and the schema text, in `public._udb_migrations`. The Redis datasource is pushed after it, as steps that are each safe to run again, with the record written last.

Pushing again does nothing:

```text
already up to date
-- datasource tasks (redis)
already up to date
```

A push that can lose data stops and lists what would be lost. Remove `stock` from `Product` (and the check and procedure that use it) and push:

```text
this push can lose data; pass --accept-data-loss to run it:
  drop column products.stock
```

Nothing was changed. `udb push --accept-data-loss` runs it. See [diff and push](/docs/cli/diff-push).

To keep changes as reviewed SQL files instead, use [migrate](/docs/cli/migrate): `udb migrate dev --name init` writes `migrations/store/<timestamp>_init/migration.sql` and applies it.

## Generate

```sh
udb generate
```

```text
wrote db/unified_db_store.ts
wrote db/unified_db_tasks.ts
wrote db/unified_db.ts
wrote db/runtime/values.ts
wrote db/runtime/orm.ts
wrote db/runtime/postgres.ts
wrote db/runtime/kv.ts
wrote db/adapters/node-postgres.ts
wrote db/adapters/bun.ts
wrote db/adapters/node-redis.ts
wrote store/unified_db.go
wrote store/unified_db_runtime.go
```

The `unified_db*` files are generated and replaced on every run. `runtime/`, `adapters/` and `unified_db_runtime.go` are written once and are then your project's code. Generation reads only the schema file; it does not connect.

## Call the client

::tabs client

::tab TypeScript

Save as `main.ts` beside `schema.udb`. This one uses Bun's built-in PostgreSQL client, so there is nothing to install:

```ts
import { bunSql } from "./db/adapters/bun.ts";
import { createClient, restock } from "./db/unified_db_store.ts";

const db = await createClient(bunSql(process.env.STORE_DATABASE_URL!));
try {
  await db.product.deleteMany();
  await db.category.deleteMany();
  await db.category.create({ data: { id: 1, name: "Hardware" } });
  await db.product.create({ data: { id: 1, categoryId: 1, sku: "BOLT-M8", name: "M8 bolt", price: 40, stock: 10 } });
  await restock(db, { productId: 1, amount: 5 });
  const bolt = await db.product.findUnique({ where: { sku: "BOLT-M8" } });
  console.log(`${bolt?.name} ${bolt?.stock}`);
} finally {
  db.close();
}
```

```sh
bun main.ts
```

```text
M8 bolt 15
```

On Node (22.18 or later), run `npm install pg` and use the other adapter; the rest is the same:

```ts
import { nodePostgres } from "./db/adapters/node-postgres.ts";

const db = await createClient(nodePostgres(process.env.STORE_DATABASE_URL!));
```

An `Int` is 64 bits, so `bolt.stock` is a `bigint` in TypeScript.

`db/unified_db.ts` opens both datasources together, one adapter each, by the names the schema gives them. The Redis side needs `npm install redis`:

```ts
import { createClient as redis } from "redis";
import { nodePostgres } from "./db/adapters/node-postgres.ts";
import { nodeRedis } from "./db/adapters/node-redis.ts";
import { createClient } from "./db/unified_db.ts";

const { store, tasks, close } = await createClient({
  store: nodePostgres(process.env.STORE_DATABASE_URL!),
  tasks: nodeRedis(await redis({ url: process.env.TASKS_REDIS_URL! }).connect()),
});

const bolt = await store.product.findUnique({ where: { id: 1 } });
if (bolt) {
  await tasks.productCache.set({ productId: bolt.id, name: bolt.name, price: bolt.price, tags: ["bolt"] });
}
console.log((await tasks.productCache.get(1))?.name);
close();
```

They are separate databases: no transaction spans the two.

::tab Go

The generated package imports only the standard library; the program picks the driver. In the directory with `schema.udb`:

```sh
go mod init shop
go get github.com/jackc/pgx/v5@v5.13.0
```

Save as `main.go`:

```go
package main

import (
	"context"
	"database/sql"
	"fmt"
	"log"
	"os"

	"shop/store"

	_ "github.com/jackc/pgx/v5/stdlib"
)

func main() {
	ctx := context.Background()
	conn, err := sql.Open("pgx", os.Getenv("STORE_DATABASE_URL"))
	if err != nil {
		log.Fatal(err)
	}
	defer conn.Close()
	db := store.New(conn)

	if _, err := db.Product.Delete(ctx, store.All()); err != nil {
		log.Fatal(err)
	}
	if _, err := db.Category.Delete(ctx, store.All()); err != nil {
		log.Fatal(err)
	}
	if _, err := db.Category.Create(ctx, store.CategoryCreate{Id: 1, Name: "Hardware"}); err != nil {
		log.Fatal(err)
	}
	if _, err := db.Product.Create(ctx, store.ProductCreate{Id: 1, CategoryId: 1, Sku: "BOLT-M8", Name: "M8 bolt", Price: 40, Stock: 10}); err != nil {
		log.Fatal(err)
	}
	if err := db.Restock(ctx, 1, 5); err != nil {
		log.Fatal(err)
	}
	bolt, err := db.Product.FindFirst(ctx, store.Query{Where: store.ProductCols.Sku.Eq("BOLT-M8")})
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(bolt.Name, bolt.Stock)
}
```

```sh
go run .
```

```text
M8 bolt 15
```

::end-tabs

See [clients](/docs/clients) for the whole API of each.

## Look at what was made

`explain` reads the schema file alone and shows what a routine becomes:

```sh
udb explain restock
```

```text
procedure restock(productId: Int, amount: Int)    datasource store (postgresql)
  call  CALL public."restock"($1, $2)
  cost  1 round trip, 1 statement; all of it commits or none
  if (…)
    raise "restock amount must be positive"
        fails the call and rolls its transaction back
  update Product … where …
      reads "products" by its condition: PostgreSQL plans it when it runs
      writes "products"
  emitted
    | CREATE OR REPLACE PROCEDURE "public"."restock"("_v_productId" bigint, "_v_amount" bigint) LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $udb$
    ...
```

`stats` reads what each server reports about itself:

```sh
udb stats
```

```text
datasource store
  server            PostgreSQL 17.10
  uptime            0m
  database          postgres (7.5 MiB)
  connections       1 of 100 (1 active, 0 idle, 0 idle in transaction)
  ...
datasource tasks
  server            Redis 8.12.2 (master)
  ...
```

`udb studio` opens a local web interface on both datasources (needs Bun; see [studio](/docs/cli/studio)).

## Next

- The full example: `examples/store` in the repository runs two PostgreSQL servers and a Redis server from one schema, with access rules, triggers, actions, search, vectors and a graph.
- [CLI reference](/docs/cli): every command and flag.
- [The language](/docs/language): [models](/docs/language/models), [access rules](/docs/language/access), [functions](/docs/language/functions).
- [PostgreSQL](/docs/postgresql) and [Redis](/docs/redis): what a push does on each.
