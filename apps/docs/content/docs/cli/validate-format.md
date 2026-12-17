# validate and format

`udb validate` checks a schema file for every datasource it declares, and `udb format` rewrites it with standard spacing. Neither connects to a server.

## udb validate

Check a schema file for its datasources without connecting.

### Synopsis

```sh
udb validate [FILE] [--datasource NAME]
```

### Description

Reads the file and everything it imports, and checks it:

- the syntax and the names: types, fields, relations, roles, routines;
- for each `postgresql` datasource, that every model placed in it lowers to PostgreSQL exactly. A construct PostgreSQL cannot honor exactly is an error at its position, not an approximation;
- for each `redis` datasource, that its models can be stored as keys;
- with several datasources, that each PostgreSQL one names its own `url env("NAME")`.

Nothing is connected to and nothing is written. The variable a `url env("NAME")` names does not have to be set.

It prints one line per PostgreSQL datasource, with the number of tables, then one per Redis datasource. With several PostgreSQL datasources each line is headed `-- datasource NAME`. A schema with no `datasource` block is one PostgreSQL database.

A mistake is printed as `FILE:LINE:COLUMN: message`. The language server ([`udb lsp`](/docs/cli/lsp-completions#udb-lsp)) uses the same parser, so an editor and `validate` cannot disagree.

`validate` does not connect, so it cannot tell whether a server has what the schema needs (an extension, a version). [`udb diff`](/docs/cli/diff-push#udb-diff) connects and reports that.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `--datasource` | `NAME` | every datasource | Report only that datasource. The whole schema is still checked. A name the schema does not declare is an error. |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The schema is valid for every datasource. |
| `1` | It is not, the file cannot be read, or `--datasource` names no datasource of the schema. |
| `2` | Usage error, including no schema file to use. |

### Examples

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

```sh
udb validate examples/store/schema.udb --datasource nope    # exit 1
```

```text
examples/store/schema.udb: the schema declares no datasource `nope`
```

A file with an unknown type (exit 1):

```text
bad.udb:2:3: unknown type `Intt`
```

With no file named, in a directory holding `schema.udb` with no `datasource` block (the first line goes to standard error):

```text
schema: schema.udb
schema.udb: valid for PostgreSQL, 1 tables
```

### See also

- [`udb format`](#udb-format), [`udb diff`](/docs/cli/diff-push#udb-diff)
- [The schema file](/docs/cli#the-schema-file)

## udb format

Rewrite a schema file with standard spacing.

### Synopsis

```sh
udb format [FILE]
```

### Description

Rewrites the file in place: one declaration per line, two-space indentation, at most one blank line between neighbours, and the names, types and attributes of neighbouring fields aligned in columns. Comments and the order of declarations are kept.

Only spacing changes. The file is checked before it is written, and a layout that would parse to a different schema is not written. A file with an error (a syntax error, or an unknown type) is reported as `validate` reports it, and is left as it is.

Only the named file is rewritten, not the files it imports. Run it on each.

`format` prints nothing on success. There is no check-only mode: it always writes.

### Flags

| Flag | Value | Default | Meaning |
| --- | --- | --- | --- |
| `-h`, `--help` | | | Show the command's help. |

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The file was written. |
| `1` | It has an error, or cannot be read or written. |
| `2` | Usage error. |

### Examples

A file laid out by hand:

```udb
model   A {
 id   Int @id // key
 name Text?



 createdAt Timestamp @default(now())
 @@map("a")
}
```

```sh
udb format schema.udb
```

prints nothing, and the file becomes:

```udb
model A {
  id   Int   @id // key
  name Text?

  createdAt Timestamp @default(now())
  @@map("a")
}
```

On a file with an error (exit 1, file unchanged):

```text
bad.udb:2:3: unknown type `Intt`
```

### See also

- [`udb validate`](#udb-validate)
- [`udb lsp`](/docs/cli/lsp-completions#udb-lsp): editors format with the same code.

## Limits

- A schema file, and each file it imports, is at most 1 MiB.
