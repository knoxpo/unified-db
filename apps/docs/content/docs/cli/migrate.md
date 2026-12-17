# migrate

`udb migrate` keeps schema changes as SQL files beside the schema file and applies them in order. Each file runs in one transaction together with its history row. PostgreSQL only.

```sh
udb migrate dev|deploy|status|resolve|reset [FILE]
```

Use it instead of [`udb push`](/docs/cli/diff-push#udb-push) when changes should be reviewed and committed as SQL and applied the same way on every database. `udb migrate` with no subcommand prints its help.

## Files

- The directory is `migrations/<datasource>/` beside the schema file; for a schema with no `datasource` block it is `migrations/default/`.
- A migration is a directory `<timestamp>_<name>` holding `migration.sql`. The timestamp is the server's UTC time, `YYYYMMDDHHMMSS`. Migrations apply in name order.
- `migration_lock.toml` is written with the first migration. Keep it in version control. A lock file that does not say `provider = "postgresql"` makes every `migrate` command refuse the directory.
- Statements in a file are separated by a line `--> statement-breakpoint`. Each piece is sent on its own, so a file cannot run two commands as one. A piece with only comments is skipped. Changes that can lose data are listed at the top as `-- data loss: …` comments.

Applied migrations are recorded in `public._udb_migration_history`: `name`, `checksum` (SHA-256 of the file's text) and `applied_at`. A schema file cannot declare or drop that table.

Each PostgreSQL datasource has its own files and its own history. A Redis datasource has none: `migrate` skips it, and `--datasource` naming one is an error.

The examples on this page ran on the `identity` datasource of `examples/store`. The `store` datasource has a range-partitioned model, which `migrate dev` refuses:

```text
-- datasource store
model StockEvent: migration files do not cover it; it is partitioned by range, so its SQL depends on the date: use push and partitions
```

Every subcommand takes `--datasource NAME` (only that PostgreSQL datasource) and `--url URL` (with several PostgreSQL datasources it needs `--datasource`). `udb help migrate dev` shows one subcommand's help.

## udb migrate dev

Write the migration that takes the files to FILE, and apply it.

### Synopsis

```sh
udb migrate dev [FILE] [--name NAME] [--create-only] [--accept-data-loss]
```

### Description

For development databases. In order:

1. Refuses a schema it cannot cover (see [Limits](#limits)) and a Citus server.
2. Applies the pending files, as `deploy` does.
3. Creates a **shadow database** on the same server, named `udb_shadow_<pid>`, replays every migration file into it, and plans from that database to the schema file. The shadow database is dropped afterwards. So the new migration follows from the files alone, not from whatever the development database happens to hold. The role needs permission to create a database.
4. When the plan is empty: `the migration files already build this schema: nothing written`.
5. When the plan can lose data and `--accept-data-loss` is absent, stops and writes nothing.
6. Writes `migrations/<datasource>/<timestamp>_<name>/migration.sql`, and `migration_lock.toml` if it is missing.
7. Unless `--create-only`, applies the file in one transaction with its history row. If it fails, the file stays written and unapplied: fix it or delete it, then run `migrate dev` again.
8. Compares the development database with the schema, and warns when they still differ: the database was changed outside the files, and `migrate reset` rebuilds it.

The plan drops what the files built and the schema no longer declares (a table, an enum, a routine): a migration is planned as a push with `--prune` is.

A role is created inside a `DO … EXCEPTION WHEN duplicate_object` block, since roles belong to the whole server and a second database there replays the same file.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--name` | `NAME` | `migration` | Name of the new migration: 1 to 60 lowercase letters, digits and underscores. |
| `--create-only` | | off | Write the file without applying it, so it can be edited first. |
| `--accept-data-loss` | | off | Write a migration that can lose data. |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url` | `URL` | from the environment | The connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The migration was written (and applied), or nothing was needed. |
| `1` | The schema is invalid or not covered, the files and history disagree, data loss was not accepted, or a migration fails. |
| `2` | Usage error. |

### Examples

```sh
udb migrate dev examples/store/schema.udb --datasource identity --name init
```

```text
wrote examples/store/migrations/identity/20261217155609_init/migration.sql
applied 20261217155609_init
```

After removing `createdAt` from `Account`:

```sh
udb migrate dev examples/store/schema.udb --datasource identity --name drop_created_at    # exit 1
```

```text
this migration can lose data; pass --accept-data-loss to write it:
  drop column accounts.created_at
```

```sh
udb migrate dev examples/store/schema.udb --datasource identity --name drop_created_at --create-only --accept-data-loss
```

```text
wrote examples/store/migrations/identity/20261217155619_drop_created_at/migration.sql
not applied: edit it, then run migrate dev or migrate deploy
```

The file it wrote:

```sql
-- data loss: drop column accounts.created_at
ALTER TABLE "public"."accounts" DROP COLUMN "created_at"
```

With the files already building the schema:

```text
the migration files already build this schema: nothing written
```

### See also

- [`udb migrate deploy`](#udb-migrate-deploy), [`udb diff`](/docs/cli/diff-push#udb-diff)

## udb migrate deploy

Apply the migration files not yet applied.

### Synopsis

```sh
udb migrate deploy [FILE] [--no-cluster]
```

### Description

Applies the migration files not yet applied, in name order, each in one transaction with its history row. It writes no files and plans nothing. For production and pipelines. It prints `applied NAME` for each, or `no pending migrations`.

A file that fails leaves neither its changes nor its history row; the files before it stay applied.

`deploy` refuses to run when the files and the history disagree: an applied migration whose file changed or is missing, or an unapplied one older than an applied one.

With a `cluster` block in the datasource, `deploy` does for it what `push` does: it verifies the cluster and refuses on a difference before anything changes, runs what cannot be in a transaction first (`ALTER SYSTEM`, a reload, slots), then the files, then the database settings and publications in a transaction of their own, recorded in `public._udb_migrations`. Subscriptions are created last, once every datasource is deployed. See [cluster](/docs/cli/cluster).

`deploy` does not ask for `--accept-data-loss`: the consent was given when the file was written.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--no-cluster` | | off | Skip the datasource's `cluster` block: no check, no setting, no slot. |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url` | `URL` | from the environment | The connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every pending file was applied, or there were none. |
| `1` | The files and the history disagree, the cluster differs, or a migration fails. |
| `2` | Usage error. |

### Examples

```sh
udb migrate deploy examples/store/schema.udb --datasource identity
```

```text
applied 20261217155619_drop_created_at
```

With nothing pending:

```text
no pending migrations
```

After a line was added to an applied file (exit 1):

```text
the migration files and the database's history disagree:
  20261217155609_init: modified since it was applied
restore the files, or on a development database run migrate reset
```

### See also

- [`udb migrate status`](#udb-migrate-status), [cluster](/docs/cli/cluster)

## udb migrate status

List the migrations: applied, pending or changed.

### Synopsis

```sh
udb migrate status [FILE]
```

### Description

Lists every migration the files or the history name, oldest first, with where it stands. Only reads.

| Status | Meaning |
| --- | --- |
| `applied` | Applied, and the file is unchanged. |
| `pending` | Not applied yet. |
| `modified since it was applied` | Applied, and the file's checksum differs now. |
| `applied, and its file is missing` | In the history, with no file. |
| `not applied, and older than an applied migration` | A file that sorts before the newest applied one. |

When not every migration is applied and unchanged it ends with `not every migration is applied and unchanged` on standard error and exits 1, so it can gate a pipeline. With no migrations it prints `no migrations`.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url` | `URL` | from the environment | The connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every migration is applied and unchanged, or there are none. |
| `1` | Not every migration is, or the database cannot be read. |
| `2` | Usage error. |

### Examples

```sh
udb migrate status examples/store/schema.udb --datasource identity
```

```text
20261217155609_init  applied
20261217155619_drop_created_at  pending
not every migration is applied and unchanged
```

After `deploy`:

```text
20261217155609_init  applied
20261217155619_drop_created_at  applied
```

With an applied file edited:

```text
20261217155609_init  modified since it was applied
20261217155619_drop_created_at  applied
not every migration is applied and unchanged
```

Before any migration is written:

```text
no migrations
```

### See also

- [`udb migrate deploy`](#udb-migrate-deploy)

## udb migrate resolve

Record a migration as applied, or forget that it was.

### Synopsis

```sh
udb migrate resolve [FILE] --applied NAME | --rolled-back NAME
```

### Description

Edits the history without running anything. Exactly one of the two flags is required. `NAME` is the directory name, such as `20261217155609_init`.

A schema with several PostgreSQL datasources needs `--datasource NAME`: `resolve` names one migration.

To adopt a database that was pushed before it had migration files: `migrate dev --create-only`, then `migrate resolve --applied` with the name it wrote.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--applied` | `NAME` | | Record `NAME` as applied, with its file's checksum, without running it. The file must exist. |
| `--rolled-back` | `NAME` | | Forget `NAME` was applied, so the next `deploy` runs it again. `NAME` must be in the history. |
| `--datasource` | `NAME` | | The PostgreSQL datasource. |
| `--url` | `URL` | from the environment | The connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The history was changed. |
| `1` | The file or the history entry is missing, or the database cannot be reached. |
| `2` | Usage error, including not exactly one of `--applied` and `--rolled-back`. |

### Examples

```sh
udb migrate resolve examples/store/schema.udb --datasource identity --rolled-back 20261217155619_drop_created_at
```

```text
forgotten: it will run again
```

```sh
udb migrate resolve examples/store/schema.udb --datasource identity --applied 20261217155619_drop_created_at
```

```text
recorded as applied
```

```sh
udb migrate resolve examples/store/schema.udb --datasource identity    # exit 2
```

```text
error: migrate resolve takes --applied NAME or --rolled-back NAME
  run `udb --help` for usage
```

### See also

- [`udb migrate status`](#udb-migrate-status)

## udb migrate reset

Drop everything in the database and apply every migration.

### Synopsis

```sh
udb migrate reset [FILE] --accept-data-loss
```

### Description

For development databases. In one transaction: every schema except PostgreSQL's own (`pg_*`, `information_schema`) is dropped with `CASCADE`, `public` is created again, and every file is run and recorded. A file that fails leaves the database as it was.

Roles belong to the server, not the database, and are not dropped.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--accept-data-loss` | | off | Required: reset deletes all data. |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url` | `URL` | from the environment | The connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The database was rebuilt. |
| `1` | `--accept-data-loss` is missing, or a migration fails. |
| `2` | Usage error. |

### Examples

```sh
udb migrate reset examples/store/schema.udb --datasource identity    # exit 1
```

```text
migrate reset drops every table and all data in the database; pass --accept-data-loss to run it
```

```sh
udb migrate reset examples/store/schema.udb --datasource identity --accept-data-loss
```

```text
database reset; applied 2 migrations
```

### See also

- [`udb migrate dev`](#udb-migrate-dev)

## Limits

- PostgreSQL only.
- `@@tenant`, range-partitioned and `@@shard` models are refused by `migrate dev`: one file cannot name every tenant's schema, range partitions depend on the date, and a shadow database has no Citus workers. Use `push` (and [`partitions`](/docs/cli/partitions-tenants-advise#udb-partitions)) for those.
- `migrate dev` does not run on a Citus server.
- There are no down migrations.
- Two migrations cannot be written within the same second: the second would not sort after the first.
- A shadow database on another server is not built.
- Nothing stops a `push` to a database that has migration files.
