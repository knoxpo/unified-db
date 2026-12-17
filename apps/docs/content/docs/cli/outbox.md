# outbox

`udb outbox` shows, and makes, the Redis writes that actions queued in PostgreSQL. `status` only reads; `drain` makes the writes in Redis and removes them from the queue.

```sh
udb outbox drain|status [FILE]
```

`udb outbox` with no subcommand prints its help.

## Background

An [action](/docs/language/outbox) can read and write PostgreSQL and also write a Redis model. The two are not one transaction. The action's Redis writes are queued as rows of the table `public._udb_outbox` inside the action's own PostgreSQL transaction, and made in Redis after it commits. An action that raises queues nothing.

A generated client drains the queue right after each action commits. `udb outbox drain` makes what was left behind: by a client that died between the commit and the drain, or by a Redis that was down.

Each queued write carries a version. The function library a push loads into Redis applies a write only when its version is newer than the one the Redis row holds, so a write made twice, or after a newer one, changes nothing. Delivery is at least once, and the outcome for a row does not depend on the order of arrival.

Both subcommands cover the PostgreSQL datasources whose actions write Redis; other datasources are skipped. A database the schema was never pushed to has no outbox table and prints `no outbox: push the schema first`.

The examples below ran on `examples/store` after three calls of its `signIn` action, with the Redis server stopped and then started again.

## udb outbox status

Show how many redis writes wait in the outbox, and the ones that failed.

### Synopsis

```sh
udb outbox status [FILE]
```

### Description

Prints how many writes wait and how long the oldest has waited, then the writes that were tried and failed (at most 20): the number of attempts, the model and the last error. It connects to PostgreSQL only and reads.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource's outbox. |
| `--url` | `URL` | from the environment | The PostgreSQL connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The status was printed, whatever it shows. |
| `1` | The schema is invalid or PostgreSQL cannot be reached. |
| `2` | Usage error. |

### Examples

```sh
udb outbox status examples/store/schema.udb
```

Three writes queued, none tried yet:

```text
-- datasource store
3 writes wait, the oldest queued 0s ago
```

After a drain while Redis was down:

```text
-- datasource store
3 writes wait, the oldest queued 1s ago
failed 1 times: SessionCache: Redis: Connection refused (os error 61)
failed 1 times: SessionCache: Redis: Connection refused (os error 61)
failed 1 times: SessionCache: Redis: Connection refused (os error 61)
```

An empty outbox:

```text
-- datasource store
0 writes wait
```

### See also

- [`udb outbox drain`](#udb-outbox-drain)

## udb outbox drain

Make the redis writes that committed actions queued.

### Synopsis

```sh
udb outbox drain [FILE] [--watch]
```

### Description

For each PostgreSQL datasource with an outbox:

1. Takes the queued rows oldest version first, a hundred to a PostgreSQL transaction.
2. Makes each by one `FCALL` of the function `udb_<datasource>_apply` on the Redis datasource the write names. That server is connected to when first needed, at the URL in the variable its `url env("NAME")` names.
3. A write that is made is deleted from the outbox, together with any older write of the same Redis row that is still queued.
4. A write that fails stays queued: its attempt count goes up and the error is stored (bounded to 500 characters, control characters escaped). The drain goes on with the rest.

One drain runs at a time for a database: it holds an advisory lock for each transaction, and another drain waits for it for up to five seconds.

When a write could not be made, a single drain ends with an error and exits 1. Nothing is lost: the write is still queued, and `udb outbox status` shows it with its error. Run `drain` again once the cause is fixed.

With `--watch` the command does not exit: it drains, sleeps one second, and drains again, until it is stopped (Ctrl-C). `made N writes` is printed only for a round that made or failed something. A failed write is reported on standard error each round and the loop continues. Run it as a long-lived process beside the application to make what clients leave behind without waiting for the next action.

`drain` needs the PostgreSQL URL of each datasource with an outbox, and the URL of every Redis datasource a queued write names. A missing variable fails that write, which stays queued. `--url` sets the PostgreSQL URL only.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--watch` | | off | Keep draining, once a second, until stopped. |
| `--datasource` | `NAME` | every PostgreSQL datasource | Only that datasource's outbox. |
| `--url` | `URL` | from the environment | The PostgreSQL connection URL. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every queued write was made, or there were none. |
| `1` | A write could not be made (without `--watch`), the schema is invalid, or PostgreSQL cannot be reached. |
| `2` | Usage error. |

### Examples

With Redis down (exit 1):

```sh
udb outbox drain examples/store/schema.udb
```

```text
-- datasource store
made 0 writes
queued redis writes: 3 could not be made and stay queued; the first: Redis: Connection refused (os error 61)
```

Once Redis is back:

```text
-- datasource store
made 3 writes
```

With `TASKS_REDIS_URL` unset and one write queued (exit 1):

```text
-- datasource store
made 0 writes
queued redis writes: 1 could not be made and stay queued; the first: datasource `tasks` reads the URL from TASKS_REDIS_URL, which is not set
```

As a long-lived process:

```sh
udb outbox drain schema.udb --watch
```

### See also

- [`udb outbox status`](#udb-outbox-status), [`udb explain`](/docs/cli/explain) (an action's Redis half), [actions](/docs/language/outbox)

## Limits

- PostgreSQL and Redis are not one transaction. Between the commit and the drain, Redis does not have the write yet.
- A write Redis refuses stays queued until it is made or the row is removed from `public._udb_outbox` by hand; there is no command that discards one.
- `status` lists at most 20 failed writes.
