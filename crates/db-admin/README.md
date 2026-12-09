# Administrative CLI

For independent Docker hosting with Studio login, private user connections, and certificate uploads, see [hosted Studio setup](../../docker/README.md). The explicit `db-admin studio --hosted` mode uses `STUDIO_*` configuration and never starts a local database.

For a local database with automatic setup and connectivity, run
`cargo run --release --locked -p db-admin` from the checkout. Or install with
`cargo install --path crates/db-admin --bin unified-db --locked` and run
`unified-db` from any terminal directory. The default opens a connected UI and
keeps the server running after you quit it. The same Rust library also backs the
advanced `db-admin` commands below.

```text
unified-db [--home DIR] [--port PORT] [COMMAND]
unified-db start | stop | restart | status | init | ui
unified-db sql SQL [PARAMETERS_JSON]
unified-db studio [--web-port PORT] [--no-open]
unified-db help [COMMAND] | COMMAND --help | --version
unified-db completions bash|zsh|fish
```

The default local profile is `$UNIFIED_DB_HOME` or `~/.unified-db`. First start
generates private mTLS credentials and a separate database encryption key with
Rust's `rcgen` and OS entropy; it never resets an existing profile or lost key.
`--port` chooses a new profile's loopback port (default 6432). Server and client
configs contain absolute paths, so the default managed workflow is independent
of the working directory. SQL and the UI use the normal Rust SDK and core
authorization. Logs contain server lifecycle metadata, not query text/results.
Local lifecycle commands currently support macOS and Linux. Private filesystem
permissions authorize the bounded Unix control socket used only for graceful
shutdown; all database data operations still require mTLS.

`stop` uses that socket and acknowledges only after the server has stopped and
released storage; it never kills a process based on an unverified PID file.
Startup is successful only after authenticated `Status` reports ready. A startup
timeout reports uncertainty rather than killing a possibly recovering server.
If another process already owns the port, startup fails without replacing keys.

Offline commands require exclusive ownership of the database directory. They fail while the server holds its storage lock. Restore and key generation refuse existing destinations; no command silently overwrites a live database or key.

For the Bun/React browser interface, run `unified-db studio` or
`cargo run -p db-admin --bin unified-db -- studio` with Bun installed. It starts
the managed local server if needed and opens Studio. For a configured server,
use `db-admin studio --client CLIENT.json [--web-port PORT] [--no-open]`.
See [Studio documentation](../../studio/README.md) for browsing, SQL drafts,
session access, receipt reconciliation, verification, and limitations.

```text
db-admin keygen KEY_FILE
db-admin check DATA_DIR KEY_FILE
db-admin inspect DATA_DIR KEY_FILE
db-admin checkpoint DATA_DIR KEY_FILE
db-admin backup DATA_DIR KEY_FILE DESTINATION
db-admin restore BACKUP_DIR KEY_FILE DESTINATION
db-admin rotate-key DATA_DIR OLD_KEY_FILE NEW_KEY_FILE
db-admin status CLIENT.json
db-admin outcome CLIENT.json REQUEST_ID
db-admin sql CLIENT.json SQL [PARAMETERS_JSON]
db-admin copy CLIENT.json SOURCE DESTINATION [CHUNK_ROWS]
db-admin tui [--client CLIENT.json] [--server SERVER.json]
```

Keys are random raw 32-byte files created with `0600` permissions. Keep them outside the data directory and back them up separately. `keygen` never prints key bytes. A lost key cannot be reconstructed by the database.

`backup` creates an encrypted snapshot and opens it in isolation to verify recovery and integrity. `restore` locks the source backup, copies into a new directory, checks recovery and indexes, records its successful metadata-only audit event, and marks a failed restore incomplete. It does not start a listener. Memory-only contents are excluded. Preserve the source backup until application-level verification succeeds.

`rotate-key` installs a full snapshot encrypted with the new key. Update the server's configured key path before restart. If interruption makes the outcome uncertain, retain both keys and resolve which installed manifest authenticates; do not delete either key or replace files manually.

Online commands read a JSON `ClientConfig` with `address`, `server_name`, `ca_cert`, `client_cert`, `client_key`, and optional `timeout_ms`. They require mutual TLS and normal core authorization. SQL parameters use the core's tagged `Value` JSON representation. SQL and status intentionally print the requested authorized output; diagnostic logging does not include bind values or query results.

## Terminal workbench

For the automatically managed local profile, launch the Rust UI with:

```sh
cargo build --release -p db-admin --locked
target/release/unified-db
```

`db-admin tui` with no options opens the same managed workflow. For an external
or manually configured server, use `db-admin tui --client CLIENT.json --server
SERVER.json`; these explicit configs must already exist and the UI does not
manage that server's lifecycle. For this advanced path, relative paths inside
configs retain the CLI's semantics: they are resolved from the working
directory, not from the config directory. There is no subprocess CLI or separate
language runtime. The workbench calls `db-client` directly.

- `1`–`4` or Tab switches between Dashboard, SQL console, Connection, and Server config.
- Dashboard: `r` requests authenticated server status.
- SQL starts with `SELECT 1;`: Enter, F5, or `r` submits once; `e` edits a statement, `p` edits its tagged JSON parameter array, and `o` looks up a request receipt. Each SQL submission has its own connection and autocommit boundary; connection-owned transactions do not span submissions.
- Settings: Up/Down selects a field, Enter edits it, Ctrl-S saves, and `l` reloads it. String fields use plain text; other fields use JSON, including the complete identity mapping and limits object. Unedited fields are preserved.
- Editors: Ctrl-G applies the draft, Escape cancels, arrows move, and Ctrl-U clears. Enter also applies a single-line text field. SQL supports multiple lines.
- PgUp/PgDn scrolls results, Left/Right pans long lines, and `q` quits. A running request must finish before quitting or saving settings.

Settings saves use the core's bounded JSON parser, preserve exact numeric values, reject duplicate keys/non-finite JSON constants, refuse symlink configs or externally changed contents, and use a private `0600` temporary file, atomic replacement, and directory synchronization. A failed directory sync reports an unknown save outcome and blocks further saves until reload. The editor is bounded to 1 MiB. Connection changes apply on the next request. Server changes require a manual restart; the server performs its normal type, certificate, identity, path, and limit checks on startup. The editor does not certify a server config as usable and does not start/stop the server or rotate database keys. Control characters and non-ASCII text are displayed as escapes without changing the underlying values; keyboard and bracketed paste support UTF-8 editing. Terminal raw mode, cursor visibility, and the alternate screen are restored on exit.

All database operations go through the existing Rust SDK/mTLS path. The UI does not open database storage or persist query history, parameters, results, or request receipts. Keep the displayed request ID when a response is lost; use `outcome` before deciding whether to retry. A missing or expired receipt does not establish rollback for volatile writes after restart. The UI never automatically retries SQL. UI and configuration tests run with `cargo test -p db-admin --locked` and in the normal workspace suite.

`copy` is an explicit export operation: it persists volatile source rows into a named existing durable destination through independently committed chunks. Both ordinary table rights and a separate source export grant are required. Completed chunks remain after cancellation or failure. Reported request IDs can be reconciled through the SDK; no whole-copy atomicity or restart-resumable volatile source is promised.

All formats remain experimental. Offline opening may recover and rewrite the current WAL; run these commands against stopped instances and preserve a verified backup before upgrades.
