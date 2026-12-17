# Installation

The `udb` command is installed from a GitHub release, from npm, or built from a checkout of the repository with Rust. The TypeScript, Go and Rust clients are not installed as packages: `udb generate` writes them, with their runtime, into your project.

::figure install

## Requirements

| What | Needed for | Version |
| --- | --- | --- |
| Rust (cargo) | building `udb` from a checkout | 1.93 or later (`rust-version` of the workspace) |
| PostgreSQL | a `postgresql` datasource | 17 or later; an older server is refused |
| Redis | a `redis` datasource | 7 or later with Redis Functions; a Redis Cluster is refused |
| Node | running a generated TypeScript client on Node | 22.18 or later (the `engines` of the store example) |
| Bun | `udb studio`; optionally running a TypeScript client | the Studio's README asks for Bun 1.3 or later |
| Go | building a generated Go client | the store example's `go.mod` declares `go 1.25.0` |
| Rust (cargo) | building a generated Rust client | edition 2024; built and tested here with 1.93 |

Nothing else is required to check a schema: `udb validate`, `udb format`, `udb explain`, `udb generate` and `udb diagram` never connect to a server.

The project's own recorded test runs were against PostgreSQL 17 and 19 and Redis 8 in Docker. The specs list PostgreSQL 18, Redis 7 and Valkey as not run.

## The `udb` command

The way to install `udb` is the install script, which fetches a prebuilt binary from the latest GitHub release. An npm launcher is prepared but not published yet. `udb` can also be built from a checkout.

Prebuilt binaries exist for macOS (Apple silicon and Intel), Linux with glibc (x64 and arm64; built on Ubuntu 24.04, so its glibc or newer) and Windows x64.

### With the install script

```sh
curl -fsSL https://github.com/knoxpo/unified-db/releases/latest/download/install.sh | sh
```

The script detects the platform, downloads `SHA256SUMS` and the matching archive, verifies the checksum and installs `udb` into `~/.udb/bin`. It tells you when that directory is not on `PATH`.

| Variable | Meaning |
| --- | --- |
| `UDB_VERSION` | the release to install, for example `0.1.0`; the latest when unset |
| `UDB_INSTALL` | the install prefix; the binary goes to its `bin/`. `~/.udb` when unset |

On Windows, download `udb-<version>-x86_64-pc-windows-msvc.zip` from the releases page and put `udb.exe` on your `PATH`.

### With npm (not published yet)

The packages below are built and checked on every release but are not on npm yet. Once they are:

In a JavaScript or TypeScript project, add the launcher as a development dependency. It works with npm, pnpm, Yarn and Bun.

```sh
npm install --save-dev @knoxpo/udb
npx udb --version
```

`@knoxpo/udb` is a small Node script (Node 20 or later). The binary comes from an optional dependency for your platform, named `@knoxpo/udb-<platform>`, for example `@knoxpo/udb-darwin-arm64`. If optional dependencies were skipped, `udb` exits with a message that names the package it expected.

### From a checkout

Clone the repository; this needs Rust. The script here is `install.sh` at the repository root, not the release installer above.

#### With install.sh

```sh
./install.sh             # udb only
./install.sh --editors   # udb, then the Zed and VS Code extensions
```

`install.sh` runs `cargo install --locked --force --path crates/udb --bin udb`, which puts `udb` in `~/.cargo/bin` (or `$CARGO_HOME/bin`), replacing the installed one. It then prints `udb --version`, warns when that directory is not on `PATH`, and warns when another `udb` comes first on `PATH`.

Run it again after pulling or changing `crates/`: an older `udb` rejects newer schema syntax, and the editors show that as errors because `udb lsp` is their language server.

With `--editors` it also runs `editors/zed/dev-install.sh` and `editors/vscode/dev-install.sh`. See [editors](/docs/editors).

#### With cargo

```sh
cargo install --locked --path crates/udb --bin udb
```

Or build without installing:

```sh
cargo build -p udb          # the binary is target/debug/udb
```

### Check it

```sh
udb --version
udb --help
```

### Shell completions

```sh
udb completions zsh > "${fpath[1]}/_udb"
udb completions bash > ~/.local/share/bash-completion/completions/udb
udb completions fish > ~/.config/fish/completions/udb.fish
```

Start a new shell afterwards. See [lsp, completions and help](/docs/cli/lsp-completions).

### The Studio's files

`udb studio` runs the web interface in the `studio/` directory with Bun. The binary looks for that directory in `UDB_STUDIO_DIR`, else in `studio/` of the checkout it was built from. A binary from a release or from npm has no such checkout: clone the repository and point `UDB_STUDIO_DIR` at its `studio/` directory. On first use it runs `bun install --frozen-lockfile` there. See [studio](/docs/cli/studio).

## The Rust crates

The workspace has two crates, both version `0.1.1`, edition 2024, licensed `MIT OR Apache-2.0`. Neither is on crates.io (the name `udb` there belongs to an unrelated project): depend on them by git, or by path from a checkout.

| Crate | Path | What it is |
| --- | --- | --- |
| `udb-schema` | `crates/udb-schema` | The schema language: parser, checker, formatter, language server, the TypeScript generator, diagrams. No database driver. |
| `udb` | `crates/udb` | The library behind the command line, and the `udb` binary: lowering to PostgreSQL, introspection, diff, push, migration files, the Go and Rust generators, statistics, the Studio's database side. |

```toml
[dependencies]
udb-schema = { path = "../unified-db/crates/udb-schema" }
udb = { path = "../unified-db/crates/udb" }
```

A sketch of what they expose (signatures from the crates; nothing here is a stable API):

```rust
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Parse a schema file with its imports, and check it.
    let schema = udb_schema::parse_file(Path::new("schema.udb"))?;
    schema.validate()?;

    // One part per postgresql datasource, each with the models placed in it.
    for part in udb::parts(&schema, None)? {
        // The PostgreSQL objects the part describes.
        let wanted = udb::desired(&part)?;
        println!("{} tables", wanted.tables.len());
    }
    Ok(())
}
```

`udb::introspect::connect(url)` and `udb::introspect::state(&mut client)` read a live database into the same shape, and `udb::diff::plan(&wanted, &live, prune)` gives the statements between the two. The generated Rust client is a separate thing: a crate `udb generate` writes into your project ([below](#the-rust-client)); it does not depend on these two.

## The TypeScript client

Nothing is installed from npm for the client itself. A `generator` block in the schema names where it goes:

```udb
generator typescript {
  kind     "client"
  output   "./typescript"
  adapters "node-postgres, bun, node-redis"
}
```

`udb generate` then writes into that directory, relative to the schema file:

| File | Written | What it is |
| --- | --- | --- |
| `unified_db.ts` | every run | The generated client. With several datasources: `unified_db_<datasource>.ts` for each, and `unified_db.ts`, which opens them together. |
| `runtime/values.ts`, `runtime/orm.ts`, `runtime/postgres.ts` | once | The runtime the client runs on. |
| `runtime/kv.ts` | once | The key-value runtime, when the client has a redis datasource. |
| `adapters/<name>.ts` | once | One file per adapter named. |

Generated files start with an `@generated` marker and are replaced on every run; a file at that path without the marker is refused, not overwritten. The runtime and adapter files are written once and are then yours to edit. `udb generate --upgrade-runtime` replaces the ones nobody edited; see [generate](/docs/cli/generate-diagram).

### Adapters and the driver each needs

The driver is the only thing you install, and only for the adapters you use.

| Adapter | File | Driver to install | Notes |
| --- | --- | --- | --- |
| `node-postgres` | `adapters/node-postgres.ts` | `npm install pg` | PostgreSQL, on Node. |
| `postgres-js` | `adapters/postgres-js.ts` | `npm install postgres` | PostgreSQL; its header says it runs on Node, Bun and Deno. |
| `bun` | `adapters/bun.ts` | none | PostgreSQL, over Bun's built-in client. |
| `node-redis` | `adapters/node-redis.ts` | `npm install redis` | Redis. |

Without an `adapters` option the defaults are `node-postgres`, `bun` and `postgres-js` when the client has a PostgreSQL datasource, plus `node-redis` when it has a Redis one.

The store example's `package.json` pins what it runs with:

```json
{
  "type": "module",
  "engines": { "node": ">=22.18" },
  "dependencies": {
    "pg": "^8.23.1",
    "redis": "^5.0.0"
  }
}
```

The repository's own client tests use `postgres` `^4.2.0` for the `postgres-js` adapter and TypeScript `5.9.3`.

The generated files import each other with `.ts` extensions (`./runtime/orm.ts`). Node 22.18 or later and Bun run them as they are. For type checking, the example's `tsconfig.json` sets `allowImportingTsExtensions` and `erasableSyntaxOnly`.

See [the TypeScript client](/docs/clients/typescript).

## The Go client

A `generator go` block names a directory inside your Go module and the package name:

```udb
generator go {
  kind        "client"
  output      "./go/store"
  package     "store"
  datasources "store"
}
```

`udb generate` writes two files there:

| File | Written | What it is |
| --- | --- | --- |
| `unified_db.go` | every run | The generated client. |
| `unified_db_runtime.go` | once | The runtime, in the same package. Yours to edit afterwards. |

A Go client holds exactly one datasource. With several in the schema, name it with `datasources "NAME"`; otherwise `udb generate` stops and says so. `package` defaults to `db`. When `gofmt` is installed, the generated file is formatted with it.

### PostgreSQL

The generated package imports only the standard library and runs on `database/sql`. Your program picks the driver and passes the `*sql.DB` to `New`. The store example uses pgx:

```go
import (
	"database/sql"

	"store-example/store"

	_ "github.com/jackc/pgx/v5/stdlib"
)

conn, err := sql.Open("pgx", os.Getenv("STORE_DATABASE_URL"))
db := store.New(conn)
```

```sh
go get github.com/jackc/pgx/v5@v5.13.0
```

`v5.13.0` is the version in the example's `go.mod`. The runtime's header also names `github.com/lib/pq` (driver name `postgres`) as an alternative; the repository's Go tests require `github.com/lib/pq v1.12.3` beside pgx.

### Redis

The Go client of a redis datasource also imports only the standard library. `New` takes a value with one method, `Do(ctx, args ...string) (any, error)`, which runs one command and returns its reply; you write it over the Redis library you use. The runtime's header shows one over go-redis.

See [the Go client](/docs/clients/go).

## The Rust client

A `generator rust` block names a directory for a crate and the crate's name:

```udb
generator rust {
  kind        "client"
  output      "./rust/db"
  package     "store_db"
  datasources "store, tasks"
}
```

`udb generate` writes a crate there:

| File | Written | What it is |
| --- | --- | --- |
| `src/lib.rs` | every run | Names the modules below. |
| `src/<datasource>.rs` | every run | The generated client of one datasource. One Rust crate holds as many datasources as `datasources` names; without it, all of them. |
| `Cargo.toml` | once | The manifest, with the drivers the crate needs. Yours to edit afterwards. |
| `src/runtime.rs` | once | The PostgreSQL runtime, when the crate has a PostgreSQL datasource. |
| `src/runtime_kv.rs` | once | The Redis runtime, when it has a Redis one. |

`package` defaults to `db`. When `rustfmt` is installed, the generated modules are formatted with it.

Nothing is installed by hand: the drivers are dependencies of the generated crate, and cargo fetches them when your program is built. Add the crate to your program by path, with Tokio:

```toml
[dependencies]
store_db = { path = "db" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

### PostgreSQL

The client runs on `tokio-postgres` with a `deadpool-postgres` pool. Your program builds the pool, with the runtime's helper or with its own TLS connector, and passes it to `Db::new`:

```rust
use store_db::runtime as rt;
use store_db::store::Db;

let db = Db::new(rt::pool(&std::env::var("STORE_DATABASE_URL")?, 16)?);
```

The generated manifest asks for `tokio-postgres` 0.7 (with its `chrono`, `serde_json` and `uuid` features), `deadpool-postgres` 0.15, `rust_decimal` 1, `chrono` 0.4, `uuid` 1, `serde` 1, `serde_json` 1, `thiserror` 2, `futures-util` 0.3 and `tokio` 1.

### Redis

The client runs on `redis` (redis-rs) 1 with its `tokio-comp` feature, over one multiplexed connection:

```rust
use store_db::tasks::Db;

let conn = redis::Client::open(url)?.get_multiplexed_async_connection().await?;
let tasks = Db::new(conn);
```

Your program needs the `redis` crate itself only to open that connection.

See [the Rust client](/docs/clients/rust), which also says why these drivers.

## Connection URLs

No command writes a URL to a file. Each datasource names the environment variable its URL is read from:

```udb
datasource store {
  provider "postgresql"
  version  "17"
  url      env("STORE_DATABASE_URL")
}
```

```sh
export STORE_DATABASE_URL=postgres://postgres:example@127.0.0.1:5432/postgres
```

`udb` reads that variable when a command connects. The generated clients do not read it: your program passes the URL, or a connection, to the adapter or driver. See [the CLI overview](/docs/cli#connection-urls) for `--url` and `DATABASE_URL`.

PostgreSQL connections use TLS when the server offers it, verified against the system's root certificates; `sslmode=require` in the URL refuses a plaintext connection. A Redis URL starts with `redis://` or `rediss://`; `rediss://` is TLS, verified the same way.

## Licence

Unified DB is copyright (c) 2026 Knoxpo and licensed under either of the [Apache License, Version 2.0](https://github.com/knoxpo/unified-db/blob/main/LICENSE-APACHE) or the [MIT license](https://github.com/knoxpo/unified-db/blob/main/LICENSE-MIT), at your option: the SPDX expression `MIT OR Apache-2.0`, as the crates, the npm packages and the VS Code extension declare it. Release archives and npm packages carry both texts.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

## Next

[Getting started](/docs/getting-started) walks through a first schema with the pieces installed here.
