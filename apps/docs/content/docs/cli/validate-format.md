# validate and format

`udb validate` checks a schema file for every datasource it declares, and `udb format` rewrites it with standard spacing. Neither connects to a server.

## udb validate

```text
udb validate [FILE]
```

Reads the file and everything it imports, and checks it:

- the syntax and the names: types, fields, relations, roles, routines;
- for each `postgresql` datasource, that every model placed in it lowers to PostgreSQL exactly. A construct PostgreSQL cannot honor exactly is an error at its position, not an approximation;
- for each `redis` datasource, that its models can be stored as keys;
- with several datasources, that each PostgreSQL one names its own `url env("NAME")`.

Nothing is connected to and nothing is written. The variable a `url env("NAME")` names does not have to be set.

### Flags

| Flag | Meaning |
| --- | --- |
| `--datasource NAME` | Report only that datasource. The whole schema is still checked. A name the schema does not declare is an error. |
| `-h`, `--help` | Show the command's help. |

### Output

One line per PostgreSQL datasource, with the number of tables, then one per Redis datasource. With several PostgreSQL datasources each line is headed `-- datasource NAME`.

```sh
udb validate examples/store/schema.udb
```

```text
-- datasource store
examples/store/schema.udb: valid for PostgreSQL, 12 tables
-- datasource identity
examples/store/schema.udb: valid for PostgreSQL, 2 tables
examples/store/schema.udb: datasource tasks: valid for Redis, 4 models stored as keys
```

```sh
udb validate examples/store/schema.udb --datasource tasks
```

```text
examples/store/schema.udb: datasource tasks: valid for Redis, 4 models stored as keys
```

A schema with no `datasource` block is one PostgreSQL database:

```text
schema.udb: valid for PostgreSQL, 1 tables
```

### Errors

A mistake is printed as `FILE:LINE:COLUMN: message` and the command exits 1.

```text
bad.udb:2:3: unknown type `Intt`
```

### Exit

`0` when the schema is valid for every datasource, `1` when it is not or the file cannot be read, `2` for a usage error.

The language server ([`udb lsp`](/docs/cli/lsp-completions#udb-lsp)) uses the same parser, so an editor and `validate` cannot disagree.

## udb format

```text
udb format [FILE]
```

Rewrites the file in place: one declaration per line, two-space indentation, at most one blank line between neighbours, and the names, types and attributes of neighbouring fields aligned in columns. Comments and the order of declarations are kept.

Only spacing changes. The file is parsed before and after; a layout that would parse to a different schema is not written. A file that does not parse is an error, exits 1, and is left as it is.

Only the named file is rewritten, not the files it imports. Run it on each.

Before:

```udb
model   A {
 id   Int @id // key
 name Text?



 createdAt Timestamp @default(now())
 @@map("a")
}
```

After `udb format schema.udb`:

```udb
model A {
  id   Int   @id // key
  name Text?

  createdAt Timestamp @default(now())
  @@map("a")
}
```

### Flags

| Flag | Meaning |
| --- | --- |
| `-h`, `--help` | Show the command's help. |

`format` prints nothing on success. There is no check-only mode: it always writes.

### Exit

`0` when the file was written, `1` when it does not parse or cannot be read or written, `2` for a usage error.

## Limits

- A schema file, and each file it imports, is at most 1 MiB.
- `validate` does not connect, so it cannot tell whether a server has what the schema needs (an extension, a version). [`udb diff`](/docs/cli/diff-push#udb-diff) connects and reports that.
