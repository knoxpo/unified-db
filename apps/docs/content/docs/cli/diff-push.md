# diff and push

`udb diff` prints what a push would run and changes nothing; `udb push` makes each datasource match the schema file. A PostgreSQL push is one transaction per datasource and is recorded; a Redis push is a list of steps that are each safe to run again, with its record written last.

## udb diff

```text
udb diff [FILE] [--tenant NAME | --all-tenants] [--no-cluster]
```

Connects to each datasource, reads what is there, and prints the difference from the schema file: SQL for a PostgreSQL datasource, steps for a Redis one. Nothing is written to any server.

The Redis datasources are printed first, then the PostgreSQL ones in the order the schema declares them.

Before anything is read, each server is checked as a push would check it: PostgreSQL 17 or later and a major version the datasource's `version` lists; for Redis, version 7 or later (or a listed one), not a Redis Cluster, and rows in the format this `udb` writes.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--tenant NAME` | shared tables only | Cover the shared tables and that tenant's `@@tenant` tables. |
| `--all-tenants` | shared tables only | Cover the shared tables and every tenant the database has. Cannot be combined with `--tenant`. |
| `--no-cluster` | off | Leave the datasource's `cluster` block out of what is printed. |
| `--datasource NAME` | every datasource | Only that datasource. |
| `--url URL` | from the environment | The connection URL. See [connection URLs](/docs/cli#connection-urls). |
| `-h`, `--help` | | Show the command's help. |

`diff` has no `--prune`: it shows the push without it, and notes what `--prune` would drop.

### What is printed

For a PostgreSQL datasource, on standard output, every statement in the order a push runs them, each ending in `;`. With tenants, each tenant's statements follow a `-- tenant NAME` line. On standard error:

- `data loss: …` for every change that can discard data (a push needs `--accept-data-loss` for them);
- `note: …` for what is left alone, such as `table public.old is not in the schema file; --prune drops it`.

For a datasource with a `cluster` block (unless `--no-cluster`), a `-- cluster NAME` section comes first: which parts a push would apply and which it would only verify, as `--` comment lines; `cluster: a push would be refused: …` on standard error for each difference a push may not change; the statements that run before the transaction, each marked `-- before the transaction, recorded on its own`. The statements that run inside the transaction (database parameters, publications) and any `CREATE SUBSCRIPTION` come last. A subscription is printed with `CONNECTION env(NAME)`: the publisher's address is never printed.

For a Redis datasource, one line per step:

```text
-- datasource tasks (redis)
load the function library
record 1 models in udb:meta, format 1
```

An empty section means the datasource already matches.

### Examples

```sh
udb diff schema.udb
udb diff schema.udb --datasource store
udb diff schema.udb --all-tenants
udb diff schema.udb > plan.sql     # statements only; notes go to standard error
```

After removing a column and a procedure from the schema:

```text
ALTER TABLE "public"."products" DROP CONSTRAINT "products_chk_983c47f5";
ALTER TABLE "public"."products" DROP COLUMN "stock";
data loss: drop column products.stock
note: procedure restock is not in the schema file; --prune drops it
```

### Exit

`0` when the difference was printed, including when it holds data loss or lines that would refuse a push. `1` when the schema is invalid, a server cannot be reached or is refused. `2` for a usage error.

## udb push

```text
udb push [FILE] [--accept-data-loss] [--prune] [--no-cluster] [--tenant NAME | --all-tenants]
```

Makes each datasource match the schema file.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--accept-data-loss` | off | Run a push that can lose data. Without it such a push stops and lists what would be lost. |
| `--prune` | off | Also drop what the database has and the file does not: tables, enum types, functions and procedures; for a `cluster` block, the publications and slots `udb` made; for Redis, the keys of a model the file no longer has. |
| `--no-cluster` | off | Skip the datasource's `cluster` block: no check, no setting, no slot, no subscription. |
| `--tenant NAME` | shared tables only | Cover the shared tables and that tenant's `@@tenant` tables, in schema `t_NAME`. |
| `--all-tenants` | shared tables only | Cover the shared tables and every tenant, in one transaction. Cannot be combined with `--tenant`. |
| `--datasource NAME` | every datasource | Only that datasource. |
| `--url URL` | from the environment | The connection URL. |
| `-h`, `--help` | | Show the command's help. |

A tenant name is 1 to 40 lowercase letters, digits and underscores, starting with a letter.

### Order

1. The PostgreSQL datasources, in the order the schema declares them, except that a datasource whose `cluster` block subscribes to another goes first, so its mirror tables exist before rows arrive.
2. The subscriptions those datasources declare, once every datasource's tables and publications exist.
3. The Redis datasources.

Each datasource is its own database: one transaction and one record each. A later one failing leaves the earlier ones applied. There is no transaction across datasources.

### A PostgreSQL datasource

1. **Connect and check.** A server older than PostgreSQL 17, or of a major version the datasource does not list, is refused.
2. **The cluster block, if there is one** (skipped with `--no-cluster`). The server's replication is read and compared with the block. `udb` prints which parts it applies and which it only verifies. A difference it may not change refuses the push before anything is changed:

   ```text
   the cluster does not match the schema, and nothing was changed:
     …
   --no-cluster pushes the schema without it
   ```

   Then what PostgreSQL cannot run in a transaction runs: `ALTER SYSTEM`, a configuration reload, replication slots. Each step is idempotent and recorded on its own.
3. **One transaction.** For the shared tables, then each tenant covered, the live database is read, the plan is made against the database as the earlier plans left it, and its statements are sent one at a time. The cluster's transactional statements (`ALTER DATABASE … SET`, publications) follow. A row is added to `public._udb_migrations` with the SQL that ran and the schema file's text. Then the transaction commits.
4. **Report.** `applied N statements`, or `already up to date` when the plan is empty (nothing is recorded then). Parameters that wait for a restart are listed as `restart needed: …`; `udb` never restarts a server.

If any statement fails, the transaction rolls back and the datasource is as it was. The cluster steps of stage 2 are outside that transaction and are not undone by it.

Each statement goes through the extended protocol on its own, so text from a schema file (a `@@check` expression, say) cannot carry a second statement past the plan.

### Data loss

These changes can discard stored data and stop the push unless `--accept-data-loss` is given:

- dropping a column;
- changing a column's type (every type change, a widening one included);
- dropping a table (only planned with `--prune`).

```text
this push can lose data; pass --accept-data-loss to run it:
  drop column products.stock
```

The message lists every such change. The command exits 1 and the transaction is not committed.

Some changes are never made by a push and are errors instead: removing or reordering the labels of an enum, changing how a table is partitioned.

Without `--prune`, a table, enum, function or procedure the file no longer declares is left in place and noted. A trigger whose routine is gone is dropped either way. Renames are declared in the schema (`@@was`, `@was`) and carried without loss; see [models](/docs/language/models).

### A Redis datasource

Redis has no catalog, so what the last push recorded is what a push compares with.

1. **Connect and check.** Refused: a major version the datasource does not list, or older than 7; a Redis Cluster; a server without Redis Functions; rows in another format than this `udb` writes.
2. **Plan.** The file is compared with the hash `udb:meta` (the row format and each model as last pushed, by key prefix) and with the function library the server holds.
3. **Steps**, each safe to run again: load the function library; rename keys for `@@was`; rename fields for `@was`; rebuild the unique values and indexes of a model whose shape changed; with `--prune`, remove the keys of a model the file no longer has.
4. **Record.** `udb:meta` and one entry of the list `udb:history` are written last, in one `MULTI`.

```text
-- datasource tasks (redis)
applied 2 steps, removed 0 keys
```

It is not one transaction: a rename or a rebuild walks the keyspace. A push that stops early leaves the old record, and the next push plans the same steps.

Removing a model's keys needs both `--prune` (to plan it) and `--accept-data-loss` (to run it). Without `--prune` the model keeps its keys and its place in the record, with a note. A changed field is recorded and noted: rows already written keep the shape they were written with.

Tenants and `--no-cluster` do not apply to a Redis datasource and are not read for it. See [Redis](/docs/redis).

### `--url`

`--url` names one server. On a schema with one datasource it replaces the environment variable. On a schema with several PostgreSQL datasources it needs `--datasource NAME`. On a schema with one PostgreSQL datasource and a Redis one, the URL is the PostgreSQL database's, and the Redis datasource is skipped with a note; push it with `--datasource NAME`.

### Examples

```sh
udb push schema.udb
udb push schema.udb --datasource store
udb push schema.udb --tenant acme
udb push schema.udb --all-tenants
udb push schema.udb --prune --accept-data-loss
udb push schema.udb --url postgres://localhost/app
```

```text
applied 10 statements
-- datasource tasks (redis)
applied 2 steps, removed 0 keys
```

### What is recorded

| Where | What |
| --- | --- |
| `public._udb_migrations` (PostgreSQL) | One row per push: `id`, `applied_at`, `sql` (the statements that ran), `schema` (the schema file's text). One more row per cluster step made outside a transaction, and per subscription created or refreshed. |
| `udb:meta` (Redis hash) | The row format and each model as last pushed. |
| `udb:history` (Redis list) | One entry per push: the server's time, the steps, the schema file's text. |

A subscription is recorded with `CONNECTION env(NAME)`, the variable's name, not the address. A schema file cannot declare or drop `_udb_migrations`.

### Exit

`0` when every datasource was pushed or was already up to date. `1` when the schema is invalid, a server is refused, a push would lose data without `--accept-data-loss`, the cluster does not match, or a statement fails. `2` for a usage error.

## Push or migrate

`push` plans against the live database each time. [`udb migrate`](/docs/cli/migrate) writes the same kind of plan to SQL files that are reviewed, committed and applied in order. Nothing stops a push to a database that has migration files; `migrate dev` then reports the difference.

`@@tenant`, range-partitioned and `@@shard` models are only covered by `push`.
