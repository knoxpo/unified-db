# generate and diagram

`udb generate` writes the clients and diagrams that the schema's `generator` blocks name; `udb diagram` writes diagrams into a directory without a block. Both read the schema file alone and never connect to a server.

## udb generate

```text
udb generate [FILE] [--upgrade-runtime [--yes]]
udb generate [FILE] --out DIR [--package NAME] [--datasource NAME]
```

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

### Generators

| Generator | Writes | Options it reads |
| --- | --- | --- |
| `typescript` | A typed client: `unified_db.ts` for one datasource; for several, `unified_db_<datasource>.ts` each and a `unified_db.ts` that opens them together. Plus the runtime and adapters, once. | `output`, `adapters`, `datasources` |
| `go` | A typed client of one datasource, PostgreSQL or Redis: `unified_db.go`. Plus `unified_db_runtime.go`, once. | `output`, `package` (default `db`), `datasources` |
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

See [clients](/docs/clients) for what the generated code offers.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--upgrade-runtime` | off | Also replace the runtime and adapter files that nobody edited. |
| `--yes` | off | With `--upgrade-runtime`: replace the edited ones too, keeping each edited copy beside it as `FILE.bak`. Alone it does nothing. |
| `--out DIR` | | Ignore the generator blocks and write only a typed Go client into `DIR` (relative to the current directory). |
| `--package NAME` | `db` | With `--out`: the Go package name. |
| `--datasource NAME` | | With `--out`: the datasource the Go client holds. Needed when the schema has several. |
| `-h`, `--help` | | Show the command's help. |

### Two kinds of file

**Generated files** (`unified_db*.ts`, `unified_db.go`, `*.mmd`, `schema.drawio`) are rewritten on every run. Each starts with an `@generated` marker in its first line. A file at one of those paths that does not carry the marker is not replaced: the command stops before writing anything.

```text
db/unified_db.ts exists and was not generated; refusing to replace it
```

**Owned files** are the runtime and the adapters: `runtime/*.ts`, `adapters/*.ts`, `unified_db_runtime.go`. They are written when missing and then left alone: they are your project's code, to edit as you like. No client package is installed. Each starts with a header that records a hash of the body as it was written:

```text
// udb:owned b0649974affd735b — written by `udb generate`; this file is yours to edit.
// `udb generate --upgrade-runtime` replaces it only while it is unedited.
```

### Upgrading the runtime

After updating `udb`, the generated client may need a newer runtime than the one in the project. `--upgrade-runtime` compares each owned file with the header's hash:

| The file | Without `--upgrade-runtime` | With it | With it and `--yes` |
| --- | --- | --- | --- |
| is missing | written | written | written |
| is unedited and older | kept | upgraded | upgraded |
| already matches the new version | kept | kept | kept |
| was edited | kept | kept, and reported | replaced; the edited copy is saved as `FILE.bak` |

```sh
udb generate schema.udb --upgrade-runtime
```

```text
kept, edited since it was written db/runtime/orm.ts
rerun with --upgrade-runtime --yes to replace the edited files too
```

```sh
udb generate schema.udb --upgrade-runtime --yes
```

```text
replaced (your copy is beside it as .bak) db/runtime/orm.ts
```

An existing `.bak` is never overwritten: move the earlier copy away first. Nothing is written through a symbolic link, and nothing outside the output directory.

### One Go client by hand

`--out` skips the generator blocks and writes one Go client:

```sh
udb generate schema.udb --out ./db --package store
udb generate examples/store/schema.udb --out ./db --package store --datasource store
```

```text
wrote ./db/unified_db.go
wrote ./db/unified_db_runtime.go
```

On a schema with several datasources, leaving `--datasource` out fails with ``the go client holds one datasource; name it with `datasources "NAME"` ``: with `--out`, name it with `--datasource NAME`.

There is no such shortcut for TypeScript; add a `generator typescript` block.

### Output

One line per file written: `wrote PATH`, `upgraded PATH`, `replaced (your copy is beside it as .bak) PATH`, or `kept, edited since it was written PATH`. Owned files that are kept as they are print nothing.

```text
wrote db/unified_db_store.ts
wrote db/unified_db_tasks.ts
wrote db/unified_db.ts
wrote db/runtime/values.ts
wrote db/runtime/orm.ts
wrote db/runtime/postgres.ts
wrote db/runtime/kv.ts
wrote db/adapters/node-postgres.ts
wrote db/adapters/node-redis.ts
```

When `gofmt` is installed, the generated Go file is formatted with it; the code compiles either way.

### What is not written

Connection URLs are never written to a generated file: a client is handed its connection by your program. Generation does not connect, so it does not check that the database matches; push the schema before running the client.

### Exit

`0` when every generator ran. `1` when the schema is invalid, there is no generator block (and no `--out`), a generator's options are wrong, names collide in the client language, or a file that was not generated is in the way. `2` for a usage error.

## udb diagram

```text
udb diagram [FILE] --format mermaid|drawio --out DIR [--diagrams LIST]
```

Writes diagrams of the schema into `DIR`. A `generator mermaid` or `generator drawio` block does the same from `udb generate`.

### Flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--format FORMAT` | required | `mermaid` (one `.mmd` file per diagram) or `drawio` (`schema.drawio`, one page per diagram). |
| `--out DIR` | required | The directory to write into, relative to the current directory. Created if missing. |
| `--diagrams LIST` | all four | Which to draw: `er`, `class`, `usecase`, `sequence`, comma separated. |
| `-h`, `--help` | | Show the command's help. |

Leaving out `--format` or `--out` is a usage error (exit 2).

### Diagrams

| Name | Mermaid file | What it draws |
| --- | --- | --- |
| `er` | `er.mmd` | Entities and their relations. |
| `class` | `class.mmd` | Models as classes. |
| `usecase` | `usecase.mmd` | Who may do what: roles and the operations the access rules grant them. |
| `sequence` | `sequence-MODEL.mmd`, one per model with access rules | How a request on that model is checked. |

The diagrams draw the whole schema, every datasource. They show the schema file, not a live database.

### Example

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
udb diagram schema.udb --format drawio --out docs --diagrams er,class
```

```text
wrote docs/schema.drawio
```

The files carry the `@generated` marker and follow the same rule as generated clients: a file at that path without the marker is not replaced. Schema text never becomes markup in a diagram: names and conditions are escaped.

When the schema has nothing for the diagrams asked for, the command prints `FILE: nothing to draw` and writes nothing.

### Exit

`0` when the diagrams were written. `1` when the schema is invalid, the format or a diagram name is unknown, or a file that was not generated is in the way. `2` for a usage error.
