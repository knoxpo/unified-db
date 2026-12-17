# Reference

One entry for every name the schema language has: its signature, its parameters, what it returns, which backend runs it, and an example with what the example becomes in PostgreSQL, in Redis and in the generated clients.

| Page | Covers |
| --- | --- |
| [Schema](/docs/reference/schema) | blocks (`datasource`, `generator`, `model`, `enum`, …), field and model attributes, types, `env()` and the other schema functions |
| [Functions](/docs/reference/functions) | routine attributes (`@procedure`, `@trigger`, `@action`), statements, reads and writes (`findOne`, `update`, `each`, `batch`, `chunk`, …), queries (`count`, `sum`, …) and built-in calls (`now`, `coalesce`, …) |
| [Keyword forms](/docs/reference/keyword-forms) | the older `function` / `procedure` / `trigger` / `action` spellings and their function forms |
| [Command line](/docs/cli) | every `udb` command and flag |
| [Clients](/docs/clients) | the generated TypeScript and Go clients |

## How the examples are checked

Every example on these pages is taken from three schema files in the repository: `apps/docs/content/examples/reference.udb`, `builtins.udb` and `builtins-redis.udb`. The tabs under an example are what `udb explain` prints for its routine and what `udb generate` writes for it. The test `crates/udb/tests/docs.rs` compares them on every run of `cargo test`, so a page and the compiler cannot drift apart.

::tabs output

::tab PostgreSQL

```text
the PL/pgSQL `udb push` loads
```

::tab Redis

```text
the Lua `udb push` loads into the datasource's function library
```

::tab TypeScript

```text
the function or type the TypeScript client exports
```

::tab Go

```text
the method or type the Go client declares
```

::end-tabs

The tab chosen is remembered across pages. There is no Rust tab yet: the [Rust client](/docs/clients/rust) has a page of its own.
