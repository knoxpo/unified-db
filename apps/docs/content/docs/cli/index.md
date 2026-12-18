# CLI reference

`udb` is one binary: it checks `.udb` schema files, pushes them to PostgreSQL and Redis, writes migration files, generates clients and diagrams, reports server statistics and starts the Studio. This page covers what every command shares; each command has its own page.

## Usage

```text
udb <command> [options]
```

`udb` with no arguments prints the help page and exits 0.

## Commands

Every command, with the summary `udb help` prints for it. Each entry gives the synopsis, the flags, the exit codes and examples captured from real runs against `examples/store`.

| Command | Summary | Connects |
| --- | --- | --- |
| [`udb validate`](/docs/cli/validate-format#udb-validate) | Check a schema file for its datasources without connecting | no |
| [`udb format`](/docs/cli/validate-format#udb-format) | Rewrite a schema file with standard spacing | no |
| [`udb explain`](/docs/cli/explain#udb-explain) | Show what a routine becomes: its call, its statements, the text pushed | no |
| [`udb generate`](/docs/cli/generate-diagram#udb-generate) | Write the clients the file's generator blocks name | no |
| [`udb diagram`](/docs/cli/generate-diagram#udb-diagram) | Write diagrams of the schema into a directory | no |
| `udb import prisma` | Convert Prisma schema files (PostgreSQL) into one udb schema; see `specs/postgres.md`, Moving from Prisma | no |
| [`udb diff`](/docs/cli/diff-push#udb-diff) | Print the SQL that push would run | reads |
| [`udb push`](/docs/cli/diff-push#udb-push) | Make the database match the file, one transaction per datasource | writes |
| [`udb migrate dev`](/docs/cli/migrate#udb-migrate-dev) | Write the migration that takes the files to the schema, and apply it | writes |
| [`udb migrate deploy`](/docs/cli/migrate#udb-migrate-deploy) | Apply the migration files not yet applied | writes |
| [`udb migrate status`](/docs/cli/migrate#udb-migrate-status) | List the migrations: applied, pending or changed | reads |
| [`udb migrate resolve`](/docs/cli/migrate#udb-migrate-resolve) | Record a migration as applied, or forget that it was | writes the history |
| [`udb migrate reset`](/docs/cli/migrate#udb-migrate-reset) | Drop everything in the database and apply every migration | writes |
| [`udb partitions`](/docs/cli/partitions-tenants-advise#udb-partitions) | Make the range partitions the date now needs | writes |
| [`udb tenants`](/docs/cli/partitions-tenants-advise#udb-tenants) | List the tenants: schemas `t_<tenant>` made by `push --tenant` | reads |
| [`udb advise`](/docs/cli/partitions-tenants-advise#udb-advise) | Propose partitions and tenant schemas | reads, when a URL is set |
| [`udb cluster check`](/docs/cli/cluster#udb-cluster-check) | Compare each server's replication with the schema's `cluster` block | reads |
| [`udb outbox status`](/docs/cli/outbox#udb-outbox-status) | Show how many Redis writes wait in the outbox, and the ones that failed | reads |
| [`udb outbox drain`](/docs/cli/outbox#udb-outbox-drain) | Make the Redis writes that committed actions queued | writes |
| [`udb info`](/docs/cli/info-stats#udb-info) | Show the server version and optional capabilities | reads |
| [`udb stats`](/docs/cli/info-stats#udb-stats) | Show what each datasource's server reports about itself | reads |
| [`udb studio`](/docs/cli/studio#udb-studio) | Open the web Studio on every datasource of the schema | reads and writes, as you use it |
| [`udb lsp`](/docs/cli/lsp-completions#udb-lsp) | Serve the Language Server Protocol on stdin and stdout | no |
| [`udb completions`](/docs/cli/lsp-completions#udb-completions) | Print a shell completion script | no |
| [`udb help`](/docs/cli/lsp-completions#udb-help) | Show help for a command | no |

`udb _studio-session FILE` also exists: a hidden command the Studio's web server starts to answer its requests. It is not for use by hand and is left out of help and completions.

## The schema file

Every command marked `[FILE]` takes the path of a `.udb` file. When it is left out, the command looks in the directory it runs in for:

1. `schema.udb`
2. `udb/schema.udb`

and prints which one it found on standard error:

```text
schema: schema.udb
```

With neither file, or with both, the command stops with a usage error (exit 2) rather than choose:

```text
error: no schema file: name one, or keep it at schema.udb or udb/schema.udb
error: both schema.udb and udb/schema.udb exist: name the one to use
```

A named file is used as named and nothing is announced. Files the schema imports are read relative to the file that imports them.

Migration files live beside the schema file, so a schema kept at `udb/schema.udb` has them in `udb/migrations/`.

```sh
udb push                       # schema.udb or udb/schema.udb of this directory
udb migrate dev --name add_orders
udb studio
```

`info`, `tenants`, `lsp`, `completions` and `help` take no file.

## Global options

`--url` and `--datasource` are accepted with any command, before or after it.

| Option | Meaning |
| --- | --- |
| `--url URL` | The connection URL, instead of the environment. It names one server, so a schema with several datasources also needs `--datasource NAME`. |
| `--datasource NAME` | With several datasources: the one to cover. |
| `-h`, `--help` | Show help: for `udb`, or for the command it follows directly. |
| `-V`, `--version` | Print `udb <version>`. Before the command only. |

### Connection URLs

A command that connects finds the URL in this order:

1. `--url URL`, when given.
2. The environment variable the datasource names with `url env("NAME")`. When that variable is not set the command stops: it does not fall back to `DATABASE_URL`.
3. `DATABASE_URL`, when the datasource names no variable, or the schema has no `datasource` block.

```udb
datasource store {
  provider "postgresql"
  version  "17"
  url      env("STORE_DATABASE_URL")
}
```

A schema with several datasources must give each PostgreSQL one its own `url env("NAME")`: `DATABASE_URL` would name none of them in particular, and the command says so.

URLs are read when a command connects and are never written to generated files, migration files or the push records. PostgreSQL connections use TLS when the server offers it, verified against the system's root certificates; `sslmode=require` in the URL refuses plaintext. A Redis URL is `redis://` or `rediss://` (TLS).

A PostgreSQL server older than 17 is refused when it is connected to. A datasource's `version` list refuses a server of another major version.

### `--datasource`

What it selects depends on the command:

| Command | With `--datasource NAME` |
| --- | --- |
| `validate` | The whole schema is still checked; only that datasource is reported. |
| `diff`, `push` | Only that datasource, PostgreSQL or Redis. |
| `partitions`, `advise`, `cluster check`, `migrate`, `outbox` | Only that PostgreSQL datasource. Naming a Redis one is an error: these commands have nothing to do for it. |
| `stats` | Only that datasource's server. |
| `generate --out DIR` | The datasources the client holds; a Go client holds one. |
| `explain`, `format`, `diagram`, `studio`, `generate` (without `--out`), `info`, `tenants` | Not used. |

With `--url` and no `--datasource`, on a schema that has a PostgreSQL datasource and a Redis one, the URL is taken to name the PostgreSQL database and the Redis datasource is skipped, with a note on standard error.

## Environment variables

| Variable | Read by | Meaning |
| --- | --- | --- |
| the name in `url env("NAME")` | every command that connects | The datasource's connection URL. |
| `DATABASE_URL` | every command that connects | The URL when no datasource names a variable; `info` and `tenants` read only this (or `--url`). |
| the name in a standby's or subscription's `env("NAME")` | `push`, `diff`, `migrate deploy`, `cluster check` | A declared standby's URL, or a publisher's address. See [cluster](/docs/cli/cluster). |
| `UDB_STUDIO_DIR` | `studio` | Where the Studio's files are, instead of `studio/` of the checkout `udb` was built from. |
| `NO_COLOR` | help, version, error lines | When set, no colours. |
| `TERM` | help, version, error lines | `dumb` turns colours off. |

Colour only ever reaches help pages and `udb`'s own `error:` line, and only when the stream is a terminal. A command's output is never styled.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The command completed. |
| `1` | The command ran and failed: an invalid schema, a database error, a refused data loss, a check that found a difference. |
| `2` | Usage error: an unknown command, a flag the command does not take, a missing value, no schema file to use. |

A usage error is printed as `error: …` with a hint, and an unknown command names the nearest one:

```text
error: unknown command 'pussh' — did you mean 'push'?
  run `udb --help` for usage
```

A PostgreSQL error is printed as `PostgreSQL: <the server's message>`.

Some commands use exit 1 as their answer, which makes them usable in pipelines: [`migrate status`](/docs/cli/migrate#udb-migrate-status) (not everything applied), [`cluster check`](/docs/cli/cluster) (a difference), [`outbox drain`](/docs/cli/outbox#udb-outbox-drain) (a write could not be made).

## Output

Results go to standard output. The `schema: <path>` line goes to standard error, as do the notes (`note: …`) and data-loss lines (`data loss: …`) of `udb diff`, so `udb diff > plan.sql` holds only statements.

When a schema has several PostgreSQL datasources, the output for each starts with `-- datasource NAME`. A Redis datasource is always headed `-- datasource NAME (redis)`.

Text a server supplies is treated as data: identifiers are quoted, and control characters are escaped before printing.

## Flags

Flags may appear anywhere on the line. A flag that takes a value takes the next word.

A flag without a value that the command does not take is a usage error (`push does not take --json`). `--tenant` on a command that has no tenants is too. Other value flags of another command (such as `--out` on `push`) are accepted and ignored.

`--help` is recognised before the command and directly after the command or subcommand, not deeper.

## Completions and help

```sh
udb help push                  # the same as: udb push --help
udb help migrate dev
udb completions zsh > "${fpath[1]}/_udb"
```

See [lsp, completions and help](/docs/cli/lsp-completions).

## Limits

- There is no `udb pull`: nothing writes a schema file from a database.
- There is no dry-run flag; [`udb diff`](/docs/cli/diff-push#udb-diff) is the dry run of a push.
- No command restarts a server, and none prints or stores a connection URL.
