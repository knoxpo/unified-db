# studio

`udb studio` starts a local web interface on every datasource of a schema. What the interface shows and how to use it is on the [Studio](/docs/studio) page; this page is about the command.

## udb studio

Open the web Studio on every datasource of the schema.

### Synopsis

```sh
udb studio [FILE] [--port PORT] [--open]
```

### Description

Browse tables and keys, run SQL or Redis commands, and watch each server's statistics. It serves `127.0.0.1` only, has no sign-in, and needs Bun.

1. Reads the schema file, so a mistake in it is reported in the terminal and not in a browser.
2. Finds the Studio's files: the directory in `UDB_STUDIO_DIR`, else `studio/` of the checkout this `udb` was built from. If `server.ts` is not there, it stops and says to set `UDB_STUDIO_DIR`.
3. On first use (no `node_modules` there), runs `bun install --frozen-lockfile` in that directory.
4. Runs `bun run server.ts`, which builds the page, listens on `127.0.0.1:PORT` and prints the address and the state of each datasource.
5. Waits. The command runs until the Studio stops; Ctrl-C stops it.

A datasource whose variable is not set is shown as such and the Studio still starts for the others.

**Connection URLs.** Each datasource's URL is read from its environment variable by a `udb` process, and stays there. The web server (Bun) starts `udb _studio-session FILE`, a hidden command that answers its requests as JSON lines on standard input and output; the URLs are never sent to the Bun process or the browser. A schema with one datasource that names no variable, or with no `datasource` block, uses `DATABASE_URL`. The schema file and the environment are read at start: restart the Studio after changing either.

**Security.**

- It listens on `127.0.0.1` only.
- There is no sign-in. An API call must name the Studio's own host and origin, so a page of another site cannot use it. Another program or user on the same machine can, with the database access the Studio holds, for as long as it runs.
- Stop it when done, and do not run it on a shared machine.
- The console runs what is typed, as written, and it is not undone.

**Requirements.**

- Bun on `PATH`. Without it: `the Studio runs on Bun, which did not start (…); install it from https://bun.sh`.
- The repository's `studio/` directory (see step 2). A `udb` installed with `cargo install` or `install.sh` remembers the checkout it was built from.
- Network access the first time, for `bun install`.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--port` | `PORT` | `5555` | The port to listen on, 0 to 65535. `0` chooses a free port. |
| `--open` | | off | Also open the address in the browser. Without it the address is only printed. |
| `-h`, `--help` | | | Show the command's help. |

`--no-open` is still accepted from when opening was the default; it does nothing now. `--url` and `--datasource` are accepted and not used: the Studio opens every datasource of the schema, each at the URL in the variable its `url env("NAME")` names.

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The Studio stopped cleanly. |
| `1` | The schema is invalid, the Studio's files or Bun are missing, `bun install` fails, or the Studio stopped with an error. |
| `2` | Usage error, such as a `--port` that is not a number from 0 to 65535. |

### Examples

With only `STORE_DATABASE_URL` set:

```sh
udb studio examples/store/schema.udb --port 0
```

```text

  ◆ Unified Studio

  Open        http://127.0.0.1:52983/
  Schema      examples/store/schema.udb
  Datasources store     PostgreSQL  ready
              identity  PostgreSQL  IDENTITY_DATABASE_URL is not set
              tasks     Redis       TASKS_REDIS_URL is not set

  Local only: any program on this machine can use it while it runs. Ctrl+C stops the Studio; the databases are untouched.
```

```sh
udb studio examples/store/schema.udb --port 70000    # exit 2
```

```text
error: --port is a number from 0 to 65535
  run `udb --help` for usage
```

Other forms:

```sh
udb studio                          # schema.udb or udb/schema.udb of this directory
udb studio schema.udb --port 0 --open
UDB_STUDIO_DIR=/opt/udb/studio udb studio schema.udb
```

### See also

- [Studio](/docs/studio), [`udb stats`](/docs/cli/info-stats#udb-stats)

## Limits

- Local only: there is no hosted Studio and no way to bind another address.
- It reads the schema once, at start.
- See [Studio](/docs/studio) for the limits of the interface itself (page sizes, what can be edited, which Redis commands are refused).
