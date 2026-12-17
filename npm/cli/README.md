# @knoxpo/udb

The `udb` command line of [Unified DB](https://knoxpo.github.io/unified-db/): one `.udb` schema
for PostgreSQL and Redis, pushed, migrated and turned into typed TypeScript and Go clients.
Experimental.

```sh
npm install --save-dev @knoxpo/udb
npx udb validate schema.udb
npx udb generate schema.udb
```

This package is a launcher. npm installs the prebuilt binary for your platform from an optional
dependency named `@knoxpo/udb-<platform>`: macOS (Apple silicon and Intel), Linux with glibc
(x64 and arm64) and Windows x64. `udb studio` needs a checkout of the repository; see the
installation page of the documentation.
