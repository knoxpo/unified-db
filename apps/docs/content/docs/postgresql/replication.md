# Replication

A `cluster` block in a `postgresql` datasource declares what the server's replication should be: parameters, physical standbys and their slots, publications and subscriptions. `udb push` verifies all of it against the live server, applies the parts a statement can apply, and refuses to change anything when the server differs in a way it may not fix.

The block's syntax is in [Cluster](/docs/language/cluster). This page is what happens on the servers, and how generated clients read from standbys.

## What a block declares

```udb
datasource main {
  provider "postgresql"
  version  "17"
  url      env("MAIN_DATABASE_URL")

  cluster {
    system {
      wal_level "logical"
      max_wal_senders "10"
    }
    database {
      statement_timeout "30s"
    }
    synchronous "any 1 (eu, us)"
    standby eu {
      slot "eu_slot"
      lag  "5s"
      url  env("MAIN_EU_URL")
    }
    standby us {
      slot "us_slot"
    }
    publication orders_feed {
      tables Order
    }
  }
}
```

| In the block | On the server | Who makes it |
| --- | --- | --- |
| `system { name "value" }` | a server parameter: `ALTER SYSTEM SET` and a reload | push, for a role that may |
| `database { name "value" }` | `ALTER DATABASE … SET` | push, for the database's owner |
| `synchronous "any 1 (eu, us)"` | the parameter `synchronous_standby_names` | push, as a `system` parameter |
| `standby NAME { … }` | a second server streaming from this one, known by its `application_name` | **you**. No statement creates a standby; push only verifies it |
| `slot "name"` in a standby | a physical replication slot on the primary | push, for a role with `REPLICATION` |
| `lag "5s"` in a standby | nothing: the bound a push checks, and clients hold a standby to | |
| `url env("NAME")` in a standby | nothing: lets `udb` ask the standby itself, and clients read from it | |
| `reader env("NAME")` | nothing: a read endpoint whose servers the primary cannot name | |
| `publication NAME { tables A, B }` | `CREATE PUBLICATION … FOR TABLE` | push, for a role that owns the tables |
| `subscription NAME { from source.publication  connect env("NAME") }` | `CREATE SUBSCRIPTION`, in another datasource | push, for a role that may |
| `manage "verify"` | nothing is changed: every part is only compared | |

`udb` keeps no list of PostgreSQL parameters. Whether a name exists and what it takes is asked of the server. A few values are refused in the schema file whatever the server, because they do not belong in one:

- a connection string (a value with `://`, `host=`, `password=`, or a parameter named `…conninfo`);
- a parameter ending in `_command`: the server would run it as a shell command;
- a parameter that decides what code the server loads (`…_library`, `…_libraries`, `dynamic_library_path`, `jit_provider`) or who may connect (`hba_file`, `ident_file`);
- `synchronous_standby_names` itself: it comes from the `synchronous` line.

## One reading

Everything on this page rests on one read-only SQL statement. It returns one JSON document: the server's role (primary or standby) and WAL position, each standby with its state, sync state and lag, each slot with the WAL it holds back, each declared parameter with what the server holds, publications, subscriptions, and `drift`, the list of differences from the declaration.

The declared values go into the statement as a literal and are joined to the server's own views, so the server computes the drift. `udb cluster check`, `udb push`, `udb stats`, the Studio and the generated clients all send this statement and read this document. They cannot disagree.

No address is read or returned: not `client_addr`, not a connection string.

A role that cannot read other sessions' statistics does not see other servers in `pg_stat_replication`. The reading says so (`the role may not read replication statistics (grant it pg_monitor), so standbys cannot be checked`) instead of reporting every standby as missing.

## `udb cluster check`

```sh
udb cluster check schema.udb
```

It prints the reading, one line per thing, and exits 1 when a declared standby, slot, parameter, publication or subscription is not as the schema says. It only reads. The lines have these forms, with the server's values where the angle brackets are:

```text
cluster            <role> at <WAL position>, synchronous any 1 (eu, us), commit <synchronous_commit>
standby eu         <state>, <sync state>, lag <bytes> / <seconds>, slot eu_slot
standby us         not connected   DRIFT: not connected
slot eu_slot       physical, active, holds <bytes> of WAL
setting wal_level  holds "replica", set "logical" (system)   DRIFT: holds "replica", the schema sets "logical"
publication orders_feed   public.orders
```

When something differs, the command ends with `the cluster does not match the schema:` and the differences.

- What is live and not in the schema (a physical slot, a publication `udb` made) is shown and does not fail the check.
- A parameter that waits for a restart is shown as `restart needed` and does not fail the check.
- A standby with `url env("NAME")` is also asked directly, when the variable is set: it must be reachable, be in recovery, and stream through its declared slot. A message names the variable, never the address.

The values a parameter holds are compared in a normal form, so `1GB` and `1024MB`, `on` and `true`, `5min` and `300s` are the same value.

## What a push does with a cluster block

PostgreSQL cannot run `ALTER SYSTEM`, a configuration reload or the creation of a slot inside a transaction. So a push with a `cluster` block has steps around the schema's transaction. In order:

**1. It prints what it may change.** For each part of the block, whether this push applies it or only verifies it, and why:

```text
cluster main
  system        verify   role "app_owner" is not superuser and holds no ALTER SYSTEM grant on every parameter
  database      apply
  slot eu_slot, us_slot   apply
  publication   apply
  standby eu, us   verify (always)
```

The mode is read from the catalogs at each push. Nothing is tried to find out.

| Part | Applied when the connected role |
| --- | --- |
| `system`, `synchronous` | is a superuser, or holds `ALTER SYSTEM` on that parameter; and the server has `allow_alter_system` on |
| `database` | is a superuser or owns the database |
| slots | is a superuser or has `REPLICATION`, and `max_replication_slots` has room |
| publications | is a superuser, or has `CREATE` on the database and owns every published table |
| subscriptions | is a superuser, or is a member of `pg_create_subscription` with `CREATE` on the database |
| standbys | never: a standby is always verified |

`manage "verify"` puts every part in verify.

**2. It refuses, before any change, a difference it may not fix.** The message lists every one and says `nothing was changed`:

- a declared standby that is not connected, not streaming, further behind than its `lag`, `async` where the `synchronous` line makes it synchronous, or connected without using its slot;
- a slot of the declared name that is logical, or has lost its WAL;
- a parameter the server does not have;
- anything that differs in a part this push only verifies;
- a publication of that name that `udb` did not make;
- a subscription that is disabled, or subscribes to another publication.

**3. It runs what cannot be in a transaction.** `ALTER SYSTEM SET name = 'value'` for each parameter that differs, one `SELECT pg_reload_conf()`, and `SELECT pg_create_physical_replication_slot('name', TRUE)` for each missing slot. Each statement is safe to run again, and each is recorded on its own as a row of `public._udb_migrations` right after it runs. If a later step or the schema's transaction fails, these stay made and recorded; the next push finds them in place and does not repeat them.

A parameter that only changes at a restart keeps its old running value after `ALTER SYSTEM`. A later push by a superuser reads the server's `postgresql.auto.conf`, sees the value is already written, and does not write it again.

**4. It runs the schema's transaction.** After the tables, the same transaction holds `ALTER DATABASE … SET` and the publication statements, since a publication names tables the transaction may create. A publication `udb` creates carries a comment that marks it as managed; only those are ever altered or dropped.

**5. It reports restarts.** `restart needed: wal_level (set "logical"); udb never restarts a server`.

**6. Subscriptions come last**, after every datasource's transaction has committed. See below.

A second push of the same block plans nothing and records nothing.

### Bringing up a standby

Step 2 comes before step 3, for every difference at once. A declared standby that is not connected refuses the push, so a push does not create a slot for a standby that does not exist yet. The order that works:

1. Push the block with its `system` settings and without the `standby`.
2. Build the standby with your own tooling (`pg_basebackup`, a managed service), with its `application_name` set to the standby's name in the schema. If it is to stream through a slot from the start, the slot is made as part of building it.
3. Add the `standby` to the block and push. The push now verifies it.

A push creates a declared slot only for a standby that is already connected and streaming without it. The standby must then be pointed at the slot: until it is, the next push is refused with ``slot `eu_slot` is not in use``. The repository's cluster test covers both halves: a push makes the slot, and the reading then reports it as not in use.

`--no-cluster` pushes the schema and skips the block entirely: no check, no setting, no slot. Its first line says so. It is for a schema fix while a standby is down.

### What is left alone

- A physical slot or a managed publication that is live and not in the schema is a `note`. `--prune` drops the publication, and drops the slot only when nothing is using it.
- A parameter taken out of the schema is not reset. There is no `ALTER SYSTEM RESET`.
- A subscription is never dropped by `--prune`.
- `udb` never restarts a server and never promotes a standby.
- Two schema files that set `system` parameters on one server see each other's values as drift.

### `diff` and `migrate deploy`

`udb diff` with a `cluster` block prints what a push would do and changes nothing: `-- cluster NAME`, the mode table as comments, each step that would run before the transaction marked `-- before the transaction, recorded on its own`, then the schema's statements, then the database settings and publications. What would refuse a push is printed as `cluster: a push would be refused: …`, and `diff` still exits 0.

`udb migrate deploy` does for a `cluster` block what a push does: it verifies, refuses on a difference, runs the steps that cannot be in a transaction, applies the pending migration files, then runs the database settings and publications in one transaction. The block is never written into a migration file; a database deployed from files gets its cluster from the schema file, at deploy. `--no-cluster` applies the files alone.

## Logical replication

A `publication` in one datasource and a `subscription` to it in another make the published models tables of both databases.

```udb
datasource reports {
  provider "postgresql"
  version  "17"
  url      env("REPORTS_DATABASE_URL")

  cluster {
    subscription orders_in {
      from    main.orders_feed
      connect env("MAIN_FROM_REPORTS_URL")
    }
  }
}

model Order in main {
  id    Int @id
  total Int
}

model Report in reports {
  id Int @id
}
```

`udb validate` counts two tables for `reports`: `Report`, and a **mirror** of `Order`.

- **A mirror** is a plain table in the subscribing database that replication fills. It has the model's columns, primary key and indexes. It has no column defaults, foreign keys, access rules, triggers, search index or vector index: those belong to the database that writes the rows. `diff`, `push` and migration files create and change it like any table.
- **Push order.** A datasource that subscribes is pushed first, whatever the order in the file, so its mirror tables, and a column added to one, exist before the publisher sends rows of that shape. Then the others, with their publications. Subscriptions are created last.
- **Creating the subscription** cannot run in a transaction, and starts a copy of the tables: `CREATE SUBSCRIPTION "orders_in" CONNECTION '…' PUBLICATION "orders_feed"`. The connection string is read from the variable `connect env("NAME")` names: the address at which the subscribing server reaches the publisher, which is often not the address you reach it at.
- **The address is never printed or stored by `udb`.** The step is recorded in `_udb_migrations` as `CONNECTION env(MAIN_FROM_REPORTS_URL)`. If PostgreSQL refuses the statement, its message is withheld, because it can repeat the address; `udb` reports the SQLSTATE alone. PostgreSQL itself keeps the string in the subscriber's catalog, readable by superusers.
- **A table added later.** When a model is added to the publication, the next push creates its mirror and runs `ALTER SUBSCRIPTION … REFRESH PUBLICATION`, recorded like any step.
- **A missing subscription** in a part this push only verifies refuses the push, and the message names the publication to subscribe to. A subscription whose worker is not running is reported and does not refuse a push: the push may be what repairs it. `udb cluster check` exits 1 for it.

What a published model must be: a model of that datasource with a primary key, not `MemoryOnly` (an unlogged table is not published) and not `@@tenant`. What a mirrored model must be: not partitioned, not sharded, in the `public` namespace, and not sharing a table name with a model of the subscribing datasource.

Limits of logical replication as built:

- A subscriber accepts writes. The generated clients refuse a write to a mirror; SQL from anywhere else does not, and a conflicting row stops the apply worker. The reading then says `its worker is not running`.
- A column dropped from a mirrored model is dropped on the subscriber first, and replication into that table stops with an error until the publisher has dropped it too, moments later in the same push.
- A mirror keeps no relation, so a client of the subscribing datasource has no include across mirrors.
- Clients do not route reads to a logical subscriber.
- The outbox table is never published: a publication lists models.

## Read routing in the clients

Nothing in PostgreSQL sends a query to a standby; a standby answers whoever connects to it. A `standby` with a `url`, or a `reader`, lets the generated client read there. The schema decides which standbys may be read from; your program hands over one connection for each; the client chooses for every call.

::tabs client

::tab TypeScript

```ts
const db = await createClient(nodePostgres(process.env.MAIN_DATABASE_URL!), {
  standbys: { eu: nodePostgres(process.env.MAIN_EU_URL!) }, // keys are the schema's standbys
});

await db.order.findMany();   // may run on eu
db.orm.routed;               // { target: "standby", standby: "eu" }
```

::tab Go

```go
db := shop.New(primary)                           // the generated package, here named shop; a *sql.DB
err := db.Route(ctx, shop.Standbys{Eu: eu})       // each a *sql.DB or *sql.Conn; nil is not read from
orders, err := db.Order.FindMany(ctx, shop.Query{})
db.Routed()                                       // Route{Target, Standby, Pinned}
```

::end-tabs

A client of a datasource without a routed standby has none of this, and sends no statement differently.

### What goes where

| Call | Goes to |
| --- | --- |
| a model read outside a transaction | a standby |
| a function proven to only read: no write, no procedure call, only functions that themselves only read, no `MemoryOnly` model | a standby |
| a transaction that only reads: `db.read(…)`, `db.as(…, …, { read: true })`; Go `db.Read`, `db.AsRead` | a standby |
| any other function, a procedure, an action, every write | the primary |
| anything inside a transaction or `as`; raw SQL | the primary |
| a read of a `@@storage(MemoryOnly)` model | the primary: an unlogged table is not on a standby |

In the Go client the routed model reads are `FindMany`, `FindFirst` and `Count`. Relation loads, traversals, `Search` and `Nearest` stay on the primary.

### The rules a client keeps

- **A standby must be a standby.** When the connections are handed over, the client asks each `pg_is_in_recovery()`: its own connection must be the primary and each standby a standby, or it refuses.
- **You read your own writes.** A client never reads from a standby anything older than its own last committed write. After a write, the next routable read takes the primary's `pg_current_wal_lsn()` and uses a standby only once that standby's `pg_last_wal_replay_lsn()` has reached it. Until then the read runs on the primary, and `routed` says `pinned: "after-write"`. The rule covers one client object: another process does not know about this one's writes.
- **Others' writes: the `lag` bound.** A standby is read from while it has replayed the position the primary had `lag` ago; `5s` when the block gives no `lag`. The primary's position is sampled, and a standby asked, at most once a second, so a read may be up to one second staler than the bound. A standby behind its bound is skipped (`pinned: "lag"`) until it catches up.
- **Standbys take turns.**
- **A failed read is retried once on the primary.** A standby may cancel a query to replay, or be gone. Nothing was written, so running the read again is safe (`pinned: "standby-error"`).

### Transactions that only read

`db.read((tx) => …)` runs its work in one `REPEATABLE READ`, `READ ONLY` transaction: one snapshot for every statement in it. With a standby to use it runs there; otherwise on the primary. A client needs no `cluster` block for it.

- In TypeScript `tx` refuses every write, procedure and action before anything is sent: `this transaction only reads`. What the client cannot see into, a raw statement or a function that writes, is refused by PostgreSQL. In Go every write is refused by PostgreSQL, with SQLSTATE 25006.
- With `as` and `auth from Model`, the row the request runs as is read on the primary first. On a standby, a role just taken away would go on applying for as long as the standby is behind.
- A standby that fails part-way is not retried on the primary: the work would run twice. The error is the caller's.

### Not handled

- **Failover.** After a promotion the recovery check at connect fails and says so. Nothing re-points a client.
- Carrying a write position between processes, so a second process waits for the first one's write.
- `reader`, two standbys on one server, a standby over its `lag`, and a standby that cancels a query were not run against real servers; the logic is covered over stand-in connections in `clients/typescript/test/route.test.ts`.
- A standby `url` and `reader` are refused beside a `@@shard` model.

## The same reading elsewhere

- `udb stats schema.udb` includes the reading for a datasource with a `cluster` block; with `--json` it is the `cluster` field.
- The [Studio](/docs/studio) shows it in its monitor.
- A generated client of a datasource with a `cluster` block has it as a call: `db.cluster.status()` in TypeScript, `db.Cluster(ctx)` in Go. It runs on the client's connection as its role, so without `pg_monitor` the result has `visible: false` and reports no standby as missing.

## What was run, and what was not

The repository's tests for this page need real servers and are skipped without them: a primary and a streaming standby (`UDB_PG_URL`, `UDB_PG_REPLICA_URL`), and a second server for logical replication (`UDB_PG_SUBSCRIBER_URL`). `specs/postgres.md` records the runs. By its own account these were not run: a synchronous standby, a parameter that waits for a restart, `allow_alter_system` off, a role with a per-parameter `ALTER SYSTEM` grant, a disabled subscription, a stopped apply worker, a non-superuser member of `pg_create_subscription`, and any managed PostgreSQL service. Treat those paths as untested.
