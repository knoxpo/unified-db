# generate and diagram

`udb generate` writes the clients and diagrams that the schema's `generator` blocks name; `udb diagram` writes diagrams into a directory without a block. Both read the schema file alone and never connect to a server.

## udb generate

Write the clients the file's generator blocks name.

### Synopsis

```sh
udb generate [FILE] [--upgrade-runtime [--yes]]
udb generate [FILE] --out DIR [--generator NAME] [--package NAME] [--datasource NAME]
```

### Description

Runs every `generator` block of the schema file, in order.

```udb
generator typescript {
  kind     "client"
  output   "./typescript"
  adapters "node-postgres, bun, node-redis"
}

generator go {
  kind        "client"
  output      "./go/store"
  package     "store"
  datasources "store"
}

generator mermaid {
  output "./diagrams"
}

generator drawio {
  output "./diagrams"
}
```

| Generator | Writes | Options it reads |
| --- | --- | --- |
| `typescript` | A typed client: `unified_db.ts` for one datasource; for several, `unified_db_<datasource>.ts` each and a `unified_db.ts` that opens them together. Plus the runtime and adapters, once. | `output`, `adapters`, `datasources` |
| `go` | A typed client of one datasource, PostgreSQL or Redis: `unified_db.go`. Plus `unified_db_runtime.go`, once. | `output`, `package` (default `db`), `datasources` |
| `rust` | A crate: `src/lib.rs` and one module per datasource, PostgreSQL or Redis. Plus `Cargo.toml` and the runtime modules, once. | `output`, `package` (the crate name, default `db`), `datasources` |
| `mermaid` | One `.mmd` file per diagram. | `output`, `diagrams` |
| `drawio` | `schema.drawio`, one page per diagram. | `output`, `diagrams` |

- `output` is required and is relative to the schema file's directory.
- `datasources` is a comma-separated list of the datasources a client holds; without it a client holds all of them. A Go client holds exactly one, so a schema with several needs `datasources "NAME"` on it. A diagram draws the whole schema and refuses the option.
- `adapters` is a comma-separated list from `node-postgres`, `postgres-js`, `bun`, `node-redis`. Without it: `node-postgres`, `bun` and `postgres-js` when the client has a PostgreSQL datasource, plus `node-redis` when it has a Redis one.
- `diagrams` is a comma-separated list from `er`, `class`, `usecase`, `sequence`; without it, all four.
- `kind` is `"client"` or `"diagram"` and is checked against the generator's name.

A schema with no `generator` block is an error unless `--out` is given:

```text
schema.udb: no generator block; add one, such as generator go { output "./db" }, or pass --out
```

**Generated files** (`unified_db*.ts`, `unified_db.go`, `*.mmd`, `schema.drawio`) are rewritten on every run. Each starts with an `@generated` marker in its first line. A file at one of those paths that does not carry the marker is not replaced: the command stops before writing anything, with `PATH exists and was not generated; refusing to replace it`.

**Owned files** are the runtime and the adapters: `runtime/*.ts`, `adapters/*.ts`, `unified_db_runtime.go`. They are written when missing and then left alone: they are your project's code, to edit as you like. No client package is installed. Each starts with a header that records a hash of the body as it was written:

```text
// udb:owned b0649974affd735b — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
```

**Upgrading the runtime.** After updating `udb`, the generated client may need a newer runtime than the one in the project. `--upgrade-runtime` compares each owned file with the header's hash:

| The file | Without `--upgrade-runtime` | With it | With it and `--yes` |
| --- | --- | --- | --- |
| is missing | written | written | written |
| is unedited and older | kept | upgraded | upgraded |
| already matches the new version | kept | kept | kept |
| was edited | kept | kept, and reported | replaced; the edited copy is saved as `FILE.bak` |

An existing `.bak` is never overwritten: move the earlier copy away first. Nothing is written through a symbolic link, and nothing outside the output directory.

**One client by hand.** `--out` skips the generator blocks and writes one client into `DIR`: a Go one, unless `--generator` names `rust` or `typescript`. A Go client holds one datasource, so on a schema with several it needs `--datasource NAME`.

**Output.** One line per file written: `wrote PATH`, `upgraded PATH`, `replaced (your copy is beside it as .bak) PATH`, or `kept, edited since it was written PATH`. Owned files that are kept as they are print nothing. When `gofmt` is installed, the generated Go file is formatted with it; the code compiles either way.

Connection URLs are never written to a generated file: a client is handed its connection by your program. Generation does not connect, so it does not check that the database matches; push the schema before running the client. See [clients](/docs/clients) for what the generated code offers.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--upgrade-runtime` | | off | Also replace runtime and adapter files nobody edited. |
| `--yes` | | off | With `--upgrade-runtime`: replace edited ones too, keeping `FILE.bak`. Alone it does nothing. |
| `--out` | `DIR` | | Ignore the generator blocks and write only one client into `DIR` (relative to the current directory). |
| `--generator` | `NAME` | `go` | With `--out`: which client, `go`, `rust` or `typescript`. |
| `--package` | `NAME` | `db` | With `--out`: the Go package or Rust crate name. |
| `--datasource` | `NAME` | | With `--out`: the datasources the client holds. A Go client holds one, so it is needed when the schema has several. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every generator ran. |
| `1` | The schema is invalid, there is no generator block (and no `--out`), a generator's options are wrong, names collide in the client language, or a file that was not generated is in the way. |
| `2` | Usage error. |

### Examples

```sh
udb generate examples/store/schema.udb
```

```text
wrote examples/store/typescript/unified_db_store.ts
wrote examples/store/typescript/unified_db_identity.ts
wrote examples/store/typescript/unified_db_tasks.ts
wrote examples/store/typescript/unified_db.ts
wrote examples/store/typescript/runtime/values.ts
wrote examples/store/typescript/runtime/orm.ts
wrote examples/store/typescript/runtime/postgres.ts
wrote examples/store/typescript/runtime/kv.ts
wrote examples/store/typescript/adapters/node-postgres.ts
wrote examples/store/typescript/adapters/bun.ts
wrote examples/store/typescript/adapters/node-redis.ts
wrote examples/store/go/store/unified_db.go
wrote examples/store/go/store/unified_db_runtime.go
wrote examples/store/diagrams/er.mmd
wrote examples/store/diagrams/class.mmd
wrote examples/store/diagrams/usecase.mmd
wrote examples/store/diagrams/sequence-Customer.mmd
wrote examples/store/diagrams/sequence-Product.mmd
wrote examples/store/diagrams/sequence-Order.mmd
wrote examples/store/diagrams/sequence-Review.mmd
wrote examples/store/diagrams/schema.drawio
```

Run again with `--upgrade-runtime` and nothing edited: the generated files are rewritten, and the owned files, already current, print nothing.

```sh
udb generate examples/store/schema.udb --upgrade-runtime
```

```text
wrote examples/store/typescript/unified_db_store.ts
wrote examples/store/typescript/unified_db_identity.ts
wrote examples/store/typescript/unified_db_tasks.ts
wrote examples/store/typescript/unified_db.ts
wrote examples/store/go/store/unified_db.go
wrote examples/store/diagrams/er.mmd
wrote examples/store/diagrams/class.mmd
wrote examples/store/diagrams/usecase.mmd
wrote examples/store/diagrams/sequence-Customer.mmd
wrote examples/store/diagrams/sequence-Product.mmd
wrote examples/store/diagrams/sequence-Order.mmd
wrote examples/store/diagrams/sequence-Review.mmd
wrote examples/store/diagrams/schema.drawio
```

One Go client by hand:

```sh
udb generate examples/store/schema.udb --out ./db --package store --datasource store
```

```text
wrote ./db/unified_db.go
wrote ./db/unified_db_runtime.go
```

One Rust crate by hand:

```sh
udb generate examples/store/schema.udb --out ./store-db --generator rust --package store_db --datasource store
```

Without `--datasource`, on this schema of three datasources (exit 1):

```text
examples/store/schema.udb: the go client holds one datasource; name it with `datasources "NAME"`
```

### See also

- [Clients](/docs/clients)
- [`udb diagram`](#udb-diagram)

## udb diagram

Write diagrams of the schema into DIR.

### Synopsis

```sh
udb diagram [FILE] --format mermaid|drawio --out DIR [--diagrams LIST]
```

### Description

Writes diagrams of the schema into `DIR`, which is created if missing. A `generator mermaid` or `generator drawio` block does the same from `udb generate`.

| Name | Mermaid file | What it draws |
| --- | --- | --- |
| `er` | `er.mmd` | Entities and their relations. |
| `class` | `class.mmd` | Models as classes. |
| `usecase` | `usecase.mmd` | Who may do what: roles and the operations the access rules grant them. |
| `sequence` | `sequence-MODEL.mmd`, one per model with access rules | How a request on that model is checked. |

The diagrams draw the whole schema, every datasource. They show the schema file, not a live database.

The files carry the `@generated` marker and follow the same rule as generated clients: a file at that path without the marker is not replaced. Schema text never becomes markup in a diagram: names and conditions are escaped.

When the schema has nothing for the diagrams asked for, the command prints `FILE: nothing to draw` and writes nothing.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--format` | `FORMAT` | required | `mermaid` (one `.mmd` file each) or `drawio` (`schema.drawio`, a page each). |
| `--out` | `DIR` | required | Directory to write into, relative to the current directory. |
| `--diagrams` | `LIST` | all | `er`, `class`, `usecase`, `sequence`; comma separated. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The diagrams were written. |
| `1` | The schema is invalid, the format or a diagram name is unknown, or a file that was not generated is in the way. |
| `2` | Usage error, including `--format` or `--out` left out. |

### Examples

```sh
udb diagram examples/store/schema.udb --format mermaid --out docs
```

```text
wrote docs/er.mmd
wrote docs/class.mmd
wrote docs/usecase.mmd
wrote docs/sequence-Customer.mmd
wrote docs/sequence-Product.mmd
wrote docs/sequence-Order.mmd
wrote docs/sequence-Review.mmd
```

```sh
udb diagram examples/store/schema.udb --format drawio --out docs --diagrams er,class
```

```text
wrote docs/schema.drawio
```

```sh
udb diagram examples/store/schema.udb --out docs        # exit 2
```

```text
error: diagram needs --format and --out
  run `udb --help` for usage
```

```sh
udb diagram examples/store/schema.udb --format svg --out docs    # exit 1
```

```text
examples/store/schema.udb: unknown format `svg`; use mermaid or drawio
```

### See also

- [`udb generate`](#udb-generate), with a `generator mermaid` or `generator drawio` block
