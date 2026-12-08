# Blog example on PostgreSQL

One schema file, [blog.udb](blog.udb), drives the tables, the typed client and the queries in
[main.ts](main.ts): relations, typed JSON, full-text search, a graph edge, vectors and a cache.

Needs Node 22.18+, Docker, and this repository built (`cargo build -p udb-pg -p db-admin`).
Run everything from the repository root.

1. Start PostgreSQL with pgvector (the example has a `Vector` field):

   ```bash
   docker run -d --name udb-blog -e POSTGRES_PASSWORD=example -p 127.0.0.1:55450:5432 pgvector/pgvector:pg17
   ```

2. Create the tables from the schema file:

   ```bash
   target/debug/udb push clients/typescript/examples/postgres/blog.udb --url postgres://postgres:example@127.0.0.1:55450/postgres
   ```

   `udb diff` with the same arguments prints the SQL instead of running it.

3. Generate the typed client (already checked in as `unified_db.ts`; rerun after editing the schema):

   ```bash
   target/debug/unified-db generate clients/typescript/examples/postgres/blog.udb --lang typescript --out clients/typescript/examples/postgres
   ```

4. Install the driver once, then run:

   ```bash
   npm --prefix clients/typescript install
   ```

   ```bash
   DATABASE_URL=postgres://postgres:example@127.0.0.1:55450/postgres node clients/typescript/examples/postgres/main.ts
   ```

Expected output:

```
created {"name":"Ann","role":"ADMIN","posts":["Postgres as a graph store","Typed JSON columns"]}
authors [["Ann",2],["Bob",1]]
six minutes or more ["Typed JSON columns","Vector search basics"]
views {"by":{},"count":3,"sum":{"views":20}}
minutes 0 is "Constraint"
search ["Postgres as a graph store","Vector search basics"]
reach in 2 hops ["Bob","Cy"]
nearest [["Postgres as a graph store",0],["Vector search basics",0.006]]
views after rollback 10
```

To change the schema, edit `blog.udb`, then repeat steps 2 and 3. A rename needs `@was("old")`
or the column is dropped and added; a change that can lose data needs `--accept-data-loss`.

What differs from the native engine is listed in [specs/postgres.md](../../../../specs/postgres.md).

## The same in Go

The Go client for this schema is checked in at `clients/go`. To regenerate it and run its
example against the database from step 2:

```bash
target/debug/udb generate clients/typescript/examples/postgres/blog.udb --out clients/go --package blog
```

```bash
cd clients/go && DATABASE_URL=postgres://postgres:example@127.0.0.1:55450/postgres go run ./cmd/example
```
