# migrate

`udb migrate` keeps schema changes as SQL files beside the schema file and applies them in order. Each file runs in one transaction together with its history row. PostgreSQL only.

```text
udb migrate dev|deploy|status|resolve|reset [FILE]
```

Use it instead of [`udb push`](/docs/cli/diff-push#udb-push) when changes should be reviewed and committed as SQL and applied the same way on every database.

## Files

```text
schema.udb
migrations/
  store/                              one directory per datasource
    migration_lock.toml               provider = "postgresql"
    20261217143804_init/
      migration.sql
    20261217143805_drop_stock/
      migration.sql
```

- The directory is `migrations/<datasource>/` beside the schema file; for a schema with no `datasource` block it is `migrations/default/`.
- A migration is a directory `<timestamp>_<name>` holding `migration.sql`. The timestamp is the server's UTC time, `YYYYMMDDHHMMSS`. Migrations apply in name order.
- `migration_lock.toml` is written with the first migration. Keep it in version control. A lock file that does not say `provider = "postgresql"` makes every `migrate` command refuse the directory.
- Statements in a file are separated by a line `--> statement-breakpoint`. Each piece is sent on its own, so a file cannot run two commands as one. A piece with only comments is skipped. Changes that can lose data are listed at the top as `-- data loss: …` comments.

```sql
-- data loss: drop column products.stock
ALTER TABLE "public"."products" DROP CONSTRAINT "products_chk_983c47f5"
--> statement-breakpoint
DROP PROCEDURE "public"."restock"(IN "_v_productId" bigint, IN _v_amount bigint)
--> statement-breakpoint
ALTER TABLE "public"."products" DROP COLUMN "stock"
```

Applied migrations are recorded in `public._udb_migration_history`: `name`, `checksum` (SHA-256 of the file's text) and `applied_at`. A schema file cannot declare or drop that table.

Each PostgreSQL datasource has its own files and its own history. A Redis datasource has none: `migrate` skips it, and `--datasource` naming one is an error.

## Shared flags

| Flag | Meaning |
| --- | --- |
| `--datasource NAME` | Only that PostgreSQL datasource. |
| `--url URL` | The connection URL. With several PostgreSQL datasources it needs `--datasource`. |
| `-h`, `--help` | Show help. `udb help migrate dev` shows one subcommand's. |

## udb migrate dev

```text
udb migrate dev [FILE] [--name NAME] [--create-only] [--accept-data-loss]
```

Writes the migration that takes the files to the schema, and applies it. For development databases.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--name NAME` | `migration` | Name of the new migration: 1 to 60 lowercase letters, digits and underscores. |
| `--create-only` | off | Write the file without applying it, so it can be edited first. |
| `--accept-data-loss` | off | Write a migration that can lose data. Without it such a migration is refused and nothing is written. |

What it does, in order:

1. Refuses a schema it cannot cover (see [Limits](#limits)) and a Citus server.
2. Applies the pending files, as `deploy` does.
3. Creates a **shadow database** on the same server, named `udb_shadow_<pid>`, replays every migration file into it, and plans from that database to the schema file. The shadow database is dropped afterwards. So the new migration follows from the files alone, not from whatever the development database happens to hold. The role needs permission to create a database.
4. When the plan is empty: `the migration files already build this schema: nothing written`.
5. When the plan can lose data and `--accept-data-loss` is absent, stops:

   ```text
   this migration can lose data; pass --accept-data-loss to write it:
     drop column products.stock
   ```

6. Writes `migrations/<datasource>/<timestamp>_<name>/migration.sql`, and `migration_lock.toml` if it is missing.
7. Unless `--create-only`, applies the file in one transaction with its history row. If it fails, the file stays written and unapplied: fix it or delete it, then run `migrate dev` again.
8. Compares the development database with the schema, and warns when they still differ: the database was changed outside the files, and `migrate reset` rebuilds it.

The plan drops what the files built and the schema no longer declares (a table, an enum, a routine): a migration is planned as a push with `--prune` is.

```sh
udb migrate dev schema.udb --name init
```

```text
wrote migrations/store/20261217143804_init/migration.sql
applied 20261217143804_init
```

```sh
udb migrate dev schema.udb --name drop_stock --create-only --accept-data-loss
```

```text
wrote migrations/store/20261217143805_drop_stock/migration.sql
not applied: edit it, then run migrate dev or migrate deploy
```

A role is created inside a `DO … EXCEPTION WHEN duplicate_object` block, since roles belong to the whole server and a second database there replays the same file.

## udb migrate deploy

```text
udb migrate deploy [FILE] [--no-cluster]
```

Applies the migration files not yet applied, in name order, each in one transaction with its history row. It writes no files and plans nothing. For production and pipelines.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--no-cluster` | off | Skip the datasource's `cluster` block: no check, no setting, no slot. |

```text
applied 20261217143805_drop_stock
```

or `no pending migrations`.

A file that fails leaves neither its changes nor its history row; the files before it stay applied.

`deploy` refuses to run when the files and the history disagree: an applied migration whose file changed or is missing, or an unapplied one older than an applied one.

```text
the migration files and the database's history disagree:
  20261217143804_init: modified since it was applied
restore the files, or on a development database run migrate reset
```

With a `cluster` block in the datasource, `deploy` does for it what `push` does: it verifies the cluster and refuses on a difference before anything changes, runs what cannot be in a transaction first (`ALTER SYSTEM`, a reload, slots), then the files, then the database settings and publications in a transaction of their own, recorded in `public._udb_migrations`. Subscriptions are created last, once every datasource is deployed. See [cluster](/docs/cli/cluster).

`deploy` does not ask for `--accept-data-loss`: the consent was given when the file was written.

## udb migrate status

```text
udb migrate status [FILE]
```

Lists every migration the files or the history name, oldest first, with where it stands. Only reads.

| Status | Meaning |
| --- | --- |
| `applied` | Applied, and the file is unchanged. |
| `pending` | Not applied yet. |
| `modified since it was applied` | Applied, and the file's checksum differs now. |
| `applied, and its file is missing` | In the history, with no file. |
| `not applied, and older than an applied migration` | A file that sorts before the newest applied one. |

```text
20261217143804_init  applied
20261217143805_drop_stock  pending
not every migration is applied and unchanged
```

Exits `1` unless every migration is `applied` (the last line above goes to standard error), so it can gate a pipeline. With no migrations it prints `no migrations` and exits `0`.

## udb migrate resolve

```text
udb migrate resolve [FILE] --applied NAME | --rolled-back NAME
```

Edits the history without running anything. Exactly one of the two flags is required.

| Flag | Meaning |
| --- | --- |
| `--applied NAME` | Record migration `NAME` as applied, with its file's checksum, without running it. The file must exist. |
| `--rolled-back NAME` | Remove `NAME` from the history, so the next `deploy` runs it again. `NAME` must be in the history. |

`NAME` is the directory name, such as `20261217143804_init`.

A schema with several PostgreSQL datasources needs `--datasource NAME`: `resolve` names one migration.

To adopt a database that was pushed before it had migration files: `migrate dev --create-only`, then `migrate resolve --applied` with the name it wrote.

```sh
udb migrate resolve schema.udb --applied 20261217143804_init
```

```text
recorded as applied
```

## udb migrate reset

```text
udb migrate reset [FILE] --accept-data-loss
```

Drops everything in the database and applies every migration file again. For development databases.

| Flag | Meaning |
| --- | --- |
| `--accept-data-loss` | Required. Without it the command refuses. |

In one transaction: every schema except PostgreSQL's own (`pg_*`, `information_schema`) is dropped with `CASCADE`, `public` is created again, and every file is run and recorded. A file that fails leaves the database as it was.

```text
database reset; applied 2 migrations
```

Roles belong to the server, not the database, and are not dropped.

## Exit

`0` when the command completed. `1` when the schema is invalid or not covered, the files and the history disagree, a migration fails, data loss was not accepted, or (`status`) not everything is applied. `2` for a usage error, including `resolve` without exactly one of its flags.

## Limits

- PostgreSQL only.
- `@@tenant`, range-partitioned and `@@shard` models are refused by `migrate dev`: one file cannot name every tenant's schema, range partitions depend on the date, and a shadow database has no Citus workers. Use `push` (and [`partitions`](/docs/cli/partitions-tenants-advise#udb-partitions)) for those.
- `migrate dev` does not run on a Citus server.
- There are no down migrations.
- Two migrations cannot be written within the same second: the second would not sort after the first.
- A shadow database on another server is not built.
- Nothing stops a `push` to a database that has migration files.
