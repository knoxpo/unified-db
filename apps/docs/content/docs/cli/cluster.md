# cluster

`udb cluster check` compares each PostgreSQL server's replication with the `cluster` block of its datasource and exits 1 on a difference. It only reads. This page also covers what `push`, `diff` and `migrate deploy` do with a `cluster` block, and `--no-cluster`.

The block itself (standbys, slots, synchronous commit, server and database parameters, publications, subscriptions) is described in [the language reference](/docs/language/cluster).

## udb cluster check

Compare each server's replication with the schema's cluster block.

### Synopsis

```sh
udb cluster check [FILE] [--datasource NAME] [--url URL]
```

### Description

For each PostgreSQL datasource that has a `cluster` block:

1. Connects to the server the datasource's URL names (the primary), and refuses a version the datasource does not list.
2. Reads the server's replication in one read-only statement: its role and WAL position, the standbys connected, the replication slots, the declared parameters with what the server holds for each, the publications and the subscriptions. The declared values are compared with it by the server, in that same statement.
3. Prints the reading, one line per item, with `DRIFT: …` on a line that differs and `restart needed` on a parameter that waits for a restart.
4. For each declared standby that has a `url env("NAME")` whose variable is set, connects to it and checks that it is a standby, and that it streams through the slot the schema gives it.

Nothing is changed: no parameter, no slot, no publication. A datasource without a `cluster` block is skipped; a schema with none prints nothing and exits 0. `udb cluster` with no subcommand prints its help.

Each line of the reading is a label and what the server reports:

| Label | Text |
| --- | --- |
| `cluster` | `primary` or `standby`, its position, the synchronous standbys, the `synchronous_commit` setting |
| `standby NAME` | state, sync state, lag in bytes and seconds, its slot; or `not connected` |
| `slot NAME` | kind, `active` or `inactive`, how much WAL it holds; `WAL lost` when the slot lost its WAL |
| `setting NAME` | what the server holds, what the schema sets, and the scope |
| `publication NAME` | its tables |
| `subscription NAME` | its publications, and `receiving`, `disabled` or `its worker is not running` |

No address is read or printed: not a client address, not a connection string. Names and states are the server's text; control characters are removed before printing.

**What counts as a difference.** A declared standby, slot, parameter, publication or subscription that is not as the schema says, and a declared standby that cannot be reached at its URL, is not a standby, or streams through another slot. Two kinds of finding are shown but do not fail the check: something live that the schema does not declare (an extra slot or publication), and a parameter that is written and waits for a restart.

When anything differs the command ends with `the cluster does not match the schema:` and one indented line per difference, then exits 1.

If the connected role may not read replication statistics, standbys cannot be checked, and the reading says so: grant the role `pg_monitor`.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource. |
| `--url` | `URL` | from the environment | The connection URL of the primary. With several PostgreSQL datasources it needs `--datasource`. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every declared part matches, or no datasource has a `cluster` block. |
| `1` | Anything differs, the schema is invalid or has no PostgreSQL datasource, or a primary cannot be reached. |
| `2` | Usage error. |

That makes it usable as a gate in a deploy pipeline or as an alert.

### Examples

`examples/store` declares no `cluster` block, so the check prints nothing and exits 0:

```sh
udb cluster check examples/store/schema.udb
```

As a pipeline gate:

```sh
udb cluster check schema.udb || echo "replication differs from the schema"
```

No reading of a server with a `cluster` block was captured for this page: it needs a primary with standbys.

### See also

- [The cluster block](/docs/language/cluster)
- [`udb push`](/docs/cli/diff-push#udb-push), [`udb migrate deploy`](/docs/cli/migrate#udb-migrate-deploy), [`udb stats`](/docs/cli/info-stats#udb-stats)

## The cluster block in push, diff and migrate deploy

[`udb push`](/docs/cli/diff-push#udb-push) and [`udb migrate deploy`](/docs/cli/migrate#udb-migrate-deploy) do the same for a `cluster` block, in this order:

1. **Detect what the connected role may change.** Nothing is tried: every answer is read from the catalogs. For each capability the push prints `apply` or `verify`, with the reason when it only verifies:

   | Capability | Applied when |
   | --- | --- |
   | `system` (server parameters, `synchronous_standby_names`) | per parameter: the server does not have `allow_alter_system` off, and the role is superuser or holds the `ALTER SYSTEM` privilege on it |
   | `database` (database parameters) | the role is superuser or owns the database |
   | `slot` | the role is superuser or has the `REPLICATION` attribute, and `max_replication_slots` has room |
   | `publication` | the role is superuser, or has `CREATE` on the database and owns every published table |
   | `subscription` | the role is superuser, or a member of `pg_create_subscription` with `CREATE` on the database |
   | `standby` | never: standbys are always only verified |

   With `manage "verify"` in the block, everything is verified and nothing applied.

2. **Verify, and refuse before any change.** A difference `udb` may not change refuses the whole push, with nothing changed: one in a part that is only verified, one in a standby, one in a subscription that exists.

   ```text
   the cluster does not match the schema, and nothing was changed:
     …
   --no-cluster pushes the schema without it
   ```

3. **Run what cannot be in a transaction**, before the schema's transaction: `ALTER SYSTEM SET …`, `SELECT pg_reload_conf()`, creating physical replication slots. Each step is idempotent and is recorded on its own as a row of `public._udb_migrations`. A value already written and waiting for a restart is not written again.

4. **Run the schema's transaction** (the plan of a push, or the migration files of a deploy).

5. **Run what can be in a transaction**: `ALTER DATABASE … SET`, publications. In a push these are part of the schema's transaction, after the tables a publication names exist. In a deploy they run in a transaction of their own after the files.

6. **Create subscriptions last**, once every datasource of the schema is done: a subscription needs its tables here and its publication there. `CREATE SUBSCRIPTION` cannot run in a transaction; each is recorded on its own. An existing subscription is refreshed (`ALTER SUBSCRIPTION … REFRESH PUBLICATION`) when a mirror table was added after it.

7. **Report restarts.** `restart needed: NAME (set "VALUE"); udb never restarts a server`.

A publication that exists and was not made by `udb` is never changed: it refuses the push until it is dropped or the one in the schema is renamed.

With `--prune`, a push also drops a publication the schema no longer has, and a physical slot the schema no longer has when nothing is using it. Without `--prune` they are left and noted.

### Addresses

A subscription's publisher address is read from the environment variable the schema names, sent in that one statement, and recorded as `CONNECTION env(NAME)`. `udb` never prints or stores it. If the statement fails, the server's message is withheld, because it can repeat the address; the error gives the SQLSTATE instead. PostgreSQL itself keeps the address in the subscriber's catalog, readable by superusers.

A declared standby's URL is read from its variable only to check it. A standby that cannot be reached is reported by its variable's name, never by its address. A variable that is not set is a note: the primary has been asked about that standby already.

### `udb diff`

[`udb diff`](/docs/cli/diff-push#udb-diff) prints the same plan without running it: a `-- cluster NAME` section with the `apply` and `verify` lines, `cluster: a push would be refused: …` for each refusing difference, the statements that would run before the transaction, and after the schema's statements the transactional ones and any `CREATE SUBSCRIPTION`.

### `--no-cluster`

| Command | With `--no-cluster` |
| --- | --- |
| `push` | The block is not checked and nothing of it is set: no parameter, no slot, no publication, no subscription. The push prints `cluster NAME: skipped (--no-cluster): not checked, nothing set`. |
| `migrate deploy` | The same. |
| `diff` | The block is left out of what is printed. |

Use it to push a schema change when the cluster is known to differ, such as during a failover.

## Limits

- `udb` never restarts a server and never promotes or rebuilds a standby. It sets what the schema declares on the primary, where the role may, and verifies the rest.
- Standbys are verified, not created.
- `cluster check` connects to a declared standby only when its `url env("NAME")` variable is set; otherwise that standby is checked from the primary only.
- A Redis datasource has no `cluster` block.
