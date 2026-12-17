# partitions, tenants and advise

Three PostgreSQL commands about how data is split: `udb partitions` keeps range partitions current, `udb tenants` lists the tenant schemas a database has, and `udb advise` proposes partitions and tenant schemas. None of them applies to a Redis datasource.

## udb partitions

```text
udb partitions [FILE] [--accept-data-loss] [--tenant NAME | --all-tenants]
```

Makes the range partitions the date now needs. A model with `@@partition(range: at, every: month, ahead: 3, keep: 24)` is stored one piece per period; the pieces for the current period and `ahead` more must exist before rows for them arrive. `udb push` creates the pieces needed on the day it runs. `udb partitions` is the upkeep in between, and is safe to run from cron.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--accept-data-loss` | off | Also drop the pieces more than `keep` periods old, with their rows. |
| `--tenant NAME` | shared tables only | Cover the shared tables and that tenant's `@@tenant` tables. |
| `--all-tenants` | shared tables only | Cover the shared tables and every tenant, in one transaction. Cannot be combined with `--tenant`. |
| `--datasource NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url URL` | from the environment | The connection URL. |
| `-h`, `--help` | | Show the command's help. |

### What it does

For each PostgreSQL datasource, in one transaction:

1. Reads the live database, including the server's date.
2. For each range-partitioned table that is already partitioned the way the file says, creates the pieces the window now needs.
3. For a model with `keep`, finds the pieces older than that. With `--accept-data-loss` each is detached and dropped (`ALTER TABLE … DETACH PARTITION`, `DROP TABLE`). Without it they are kept and listed on standard error:

   ```text
   kept until --accept-data-loss: drop partition "public"."stock_events_p2024_11" and its rows
   ```

   Pieces are named `<table>_pYYYY_MM` for `every: month` (`_pYYYY_MM_DD` for `day`, `_pYYYY` for `year`); a range-partitioned table also has a `<table>_default` piece.

4. Records the statements and the schema file's text as one row of `public._udb_migrations`, and commits.

It prints `applied N statements`, or `already up to date` when there is nothing to do (nothing is recorded then).

A table that is not partitioned as the file says is left alone with `note: … is not partitioned as the file says; run push first`. Pieces `udb` did not name are never touched. `partitions` changes nothing but partitions: other differences between the file and the database are left to `push`.

### Examples

```sh
udb partitions schema.udb
udb partitions schema.udb --all-tenants
udb partitions schema.udb --accept-data-loss    # also drop pieces past keep
```

A crontab line that keeps the window current every night:

```text
15 2 * * *  cd /srv/app && udb partitions schema.udb --all-tenants
```

### Exit

`0` when the partitions are current. `1` when the schema is invalid, the server is refused or a statement fails. `2` for a usage error. Pieces kept for want of `--accept-data-loss` do not make it fail.

## udb tenants

```text
udb tenants
```

Lists the tenants of a database, one name per line: the schemas named `t_<tenant>`, which `udb push --tenant NAME` makes for a schema with `@@tenant` models. Only reads.

It takes no schema file. The URL is `--url`, else `DATABASE_URL`; a datasource's `url env("NAME")` is not read, since no schema is.

```sh
udb tenants --url "$STORE_DATABASE_URL"
```

```text
acme
globex
```

A database with no tenants prints nothing. Any schema whose name starts with `t_` is listed, whoever made it.

### Flags

| Flag | Meaning |
| --- | --- |
| `--url URL` | The connection URL; else `DATABASE_URL`. |
| `-h`, `--help` | Show the command's help. |

### Exit

`0` when the list was printed, `1` when there is no URL or the server cannot be reached or is older than PostgreSQL 17, `2` for a usage error.

### Working with tenants

```sh
udb push schema.udb                   # the shared tables
udb push schema.udb --tenant acme     # the shared tables and acme's, in schema t_acme
udb push schema.udb --all-tenants     # the shared tables and every tenant's
udb diff schema.udb --all-tenants
udb tenants
```

A tenant name is 1 to 40 lowercase letters, digits and underscores, starting with a letter. There is no command that removes a tenant.

## udb advise

```text
udb advise [FILE] [--json]
```

Proposes how to split a schema's data: partitions, tenant schemas, and upkeep of partitions that exist. It only reads, and it changes neither the schema file nor the database.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--json` | off | Print the advice as JSON instead of text. |
| `--datasource NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url URL` | from the environment | The connection URL. |
| `-h`, `--help` | | Show the command's help. |

### With and without a database

For each PostgreSQL datasource, `advise` uses the database's own statistics when a URL is available (`--url`, or the variable the datasource names is set): the planner's row estimate, the table's size, and its insert, update and delete counts. When no URL is available it reads the schema file alone, and says less: without statistics a proposal is a guess and is marked `low`.

When a URL is available and the server cannot be reached, the command fails; it does not fall back to the schema alone.

### What it proposes

| Kind | When | Proposal |
| --- | --- | --- |
| `partition` | A table with a time field that is large (10 million rows or 10 GiB) and mostly appended to | `@@partition(range: FIELD, every: month, ahead: 3)`; `every: day` from a billion rows |
| `partition` | No statistics, and the model reads like a log ordered by a time field | The same, at `low` confidence |
| `partition` | A table of 100 million rows or more with no time field | `@@partition(hash: KEY, count: 16)`, at `low` confidence |
| `tenant` | Shared models that each hold a key into the same organization-like model | `@@tenant` on them |
| `upkeep` | A range-partitioned table whose default piece holds rows, that lacks pieces it should have, or that is large and keeps every piece | Move the rows or raise `ahead`; run `udb partitions` on a schedule; add `keep: 24` |

Each piece of advice carries the schema text to add, other changes that one forces (such as a wider primary key), the reason, what following it costs or breaks, a confidence (`high`, `medium`, `low`) and the statistics it rests on. The rules are fixed and stated in the reason, so the reasoning can be checked.

### Output

```text
partition [high] StockEvent
  add:    @@partition(range: at, every: month, ahead: 3)
  and:    @@id([id, at])
  why:    …
  cost:   the table must be created anew: push refuses to convert an existing table
  stats:  25000000 rows, 4294967296 bytes, 25000000 inserts, 0 updates, 0 deletes
```

The block above shows the layout; the values are illustrative. With nothing to propose:

```text
no advice: nothing in the schema or its statistics calls for splitting data
```

With `--json`, each datasource prints one JSON array of objects with the fields `kind`, `models`, `change`, `also`, `reason`, `cost`, `confidence` and `evidence`. An empty array means no advice. With several PostgreSQL datasources each array follows a `-- datasource NAME` line, so the output as a whole is not one JSON document: use `--datasource NAME` to get one.

Advice is acted on by editing the schema file and looking at the result with [`udb diff`](/docs/cli/diff-push#udb-diff).

### Exit

`0` when the advice was printed, including when there is none. `1` when the schema is invalid or has no PostgreSQL datasource, or a reachable URL's server fails. `2` for a usage error.
