# Native wire protocol, version 6

Experimental. This describes the protocol as implemented in
`crates/db-core/src/wire.rs` and `crates/db-server/src/lib.rs`; the code is
authoritative, and the version changes without a compatibility promise. It exists
so a client can be written in a language other than Rust. `db-client` (Rust) and
`clients/typescript` speak it.

## Transport

- TCP with mutual TLS (TLS 1.2 or 1.3). There is no plaintext listener.
- The server requires a client certificate signed by its configured client CA and
  maps the SHA-256 fingerprint of the leaf certificate to a principal, tenant and
  administrator flag. Identity is never a request field. The mapping is rechecked on
  every request.
- After the TLS handshake there is no further handshake. Each request carries the
  protocol version.

## User access

A server may open a second listener for people (`user_access` in the server configuration).
It is off unless configured, has its own connection limit, and uses the same TLS server
certificate.

- `require: "password"`: no client certificate. `require: "certificate_and_password"`: the
  device must present a certificate signed by the client CA that is not a service identity.
- The first request must be `{"Login": {"username": "…", "password": "…"}}`, at most 4096
  bytes, answered with `"Ok"`. The password travels only inside TLS; a client must verify the
  server certificate before sending it. Anything else first, or a failed login, is answered
  with `"Denied"` and the connection is closed.
- `"Denied"` does not say why: unknown name, wrong password, disabled user, a name locked
  after 5 failures in a row (for 60 seconds), or more than 10 attempts from one address in 60
  seconds.
- After login the connection is an ordinary one. Its principal is the user name, with the
  tenant and administrator flag from the user record; tables, roles and grants apply as to
  any principal. The record is rechecked on every request, so disabling or changing a user
  ends its sessions.
- Users are host configuration (name, tenant, Argon2 password hash, administrator flag,
  disabled flag). No request creates or changes one. A user may not share a name and tenant
  with a certificate identity.
- Every checked login is written to the audit record as `login`, and a login that cannot be
  recorded is refused. An attempt on a locked name is checked and recorded like any wrong
  password, so it costs and looks the same as an unknown name. Refusals by the per-address
  limit are counted (`refused_logins`) but not recorded one by one; an IPv6 /64 network
  counts as one address, and addresses beyond the 4096 tracked share one allowance.
- `Login` on the application listener, or after the first request, is `"Denied"`.

`db-client` connects this way with `Client::connect_user`. `clients/typescript` does not yet.

## Framing

Each message, in both directions, is:

```
4 bytes   payload length, unsigned big-endian
N bytes   UTF-8 JSON
```

Length 0 and lengths above 16 MiB are rejected. The JSON may not repeat a key within
an object and may nest at most 64 levels. Numbers are exact: 64-bit and 128-bit
integers travel as plain JSON numbers of arbitrary precision, so a client must parse
them without converting to binary floating point.

A connection carries up to 32 requests at once (`wire::MAX_IN_FLIGHT`). A client may send a
request before earlier ones are answered, and matches each response to its request by
`request_id`: responses arrive as requests finish, not in the order sent. Past 32 in flight the
server stops reading until one finishes, so a client that keeps writing without reading can
stall.

What a client may rely on when it does not wait for responses:

- Requests naming a transaction, and requests that touch what the connection holds (`Begin`,
  `Commit`, `Rollback`, savepoints, database and namespace selection, copy jobs, `Outcome`,
  `Capabilities`, maintenance), run one at a time in the order sent. This includes requests of
  different transactions on one connection: use separate connections to run transactions side
  by side.
- Any other request outside a transaction may run alongside the others. It uses the database
  and namespace selected by the requests sent before it.
- There is no order between two independent requests outside a transaction. A client that
  needs one to see the other waits for the first response.

A client that sends one request and reads its response before the next sees no difference from
version 3. An idle connection is closed after the server's socket timeout. `db-client` sends
several at once through `Client::pipeline`; `clients/typescript` still sends one at a time.

## Request and response

```json
{"version": 6, "request_id": "client-chosen", "transaction": null, "operation": "Begin"}
```

```json
{"version": 6, "request_id": "client-chosen", "result": {"Ok": {"Transaction": 7}}}
```

- `version` must be `6` (`wire::VERSION`). Any other value is the error `{"Unsupported": "protocol version"}`.
- `request_id` is 1 to 256 bytes and is echoed. A client should treat a response whose ID
  matches no request it is waiting on as a protocol failure and drop the connection.
- `transaction` is `null` or a handle returned by `Begin`.
- `deadline_ms` is optional: how long after the server receives the request it may still be
  started. Past that the request is refused with `Busy` and none of it runs. Work that has
  started is not interrupted by it.
- `result` is `{"Ok": output}` or `{"Err": error}`.

Enumerations use one JSON shape throughout: a variant without data is a string
(`"Begin"`), a variant with data is a single-key object (`{"Sql": {"query": "…",
"params": []}}`).

## A busy server

`{"Busy": {"retry_after_ms": n}}` means the request was refused before any of it ran, so
sending it again, with the same `request_id`, is always safe. `retry_after_ms` (10 to 5000) is
an estimate from recent request times. It is the answer when:

- The server has admitted as many requests as it takes on at once (`request_capacity`, by
  default four per worker thread). Ordinary requests are refused first. Requests naming a
  transaction, and those on connection state such as `Begin`, `Commit` and maintenance, are
  admitted up to twice that, so work already begun can finish.
- A request's `deadline_ms` passed before a worker started it.
- The application listener is at its connection limit, or too many connections are being
  admitted at once. The handshake completes, the first request (at most 4096 bytes) is
  answered `Busy`, and the connection is closed. At most 32 connections are answered this way
  at a time; beyond that a connection is closed without an answer, as before.

`db-client` and `clients/typescript` wait `retry_after_ms` (at most one second) and send the
request again, twice, before reporting `Busy`.

## Values

| Value | JSON |
| --- | --- |
| null | `"Null"` |
| boolean | `{"Bool": true}` |
| 64-bit integer | `{"Int": 5}` |
| decimal | `{"Decimal": {"coefficient": 12345, "scale": 2}}` (`coefficient` is a 128-bit integer; the value is `coefficient / 10^scale`) |
| finite double | `{"Float": 1.5}` (non-finite values cannot be sent) |
| text | `{"Text": "…"}` |
| bytes | `{"Bytes": [0, 255]}` (array of byte values) |
| UUID | `{"Uuid": [16 byte values]}` |
| timestamp | `{"Timestamp": microseconds since the Unix epoch}` |
| date | `{"Date": days since 1970-01-01}` |
| time | `{"Time": microseconds since midnight}` |
| interval | `{"Interval": {"months": 1, "micros": 0}}` |
| array | `{"Array": [value, …]}` |
| JSON | `{"Json": any JSON}` |
| file | `{"File": …}` (inline bytes or an object-storage reference) |

A row is an object from column name to value. A key is an array of values in
primary-key order.

## Transactions

- `"Begin"` (with `transaction: null`) returns `{"Transaction": id}`. Later requests
  name it in `transaction`. Handles belong to the connection and end with it; an
  unfinished transaction is discarded.
- `"Commit"` returns `{"Receipt": …}`. `"Rollback"` returns `"Ok"`.
- `"Savepoint"` returns `{"Savepoint": id}`; `{"RollbackTo": {"savepoint": id}}`
  returns to it.
- `"Cancel"` with a transaction handle asks the server to stop its running statement.
  It may come from another connection of the same principal, tenant and database.
- A serialization conflict is the error `"Conflict"`. Start a new transaction to
  retry; false conflicts are expected.

A request with `transaction: null` that writes is committed on its own and returns
**only a receipt**, not the statement's rows or affected count. A client that needs
`RETURNING` rows or an affected count runs the statement inside a transaction.

## Receipts and retries

A receipt holds the database incarnation, commit sequence, request ID, a digest of
the request, whether it is durable, and an expiry time.

- Sending the same `request_id` with the same lone write again returns the stored
  receipt instead of applying it twice. The same ID with a different request is the
  error `"RequestMismatch"`.
- `{"Outcome": {"id": "…"}}` returns `{"Outcome": receipt}` or `{"Outcome": null}`.
- After a lost response to a commit, or the error `"CommitUnknown"`, look the request
  ID up. An expired or uncertain lookup is the error `"ReceiptExpired"`; it does not
  authorize a replay. An ID stays expired for the expired-ID horizon (7 days by default)
  after its receipt expires; after that it is forgotten and a request under it is new.
- `db-client` and `clients/typescript` do this themselves. A request outside a transaction
  that loses its connection is resent under the same ID on a new connection, with the selected
  database and namespace restored. A lost `Commit` gets one `Outcome` lookup; no receipt leaves
  the outcome unknown, because the commit may still be running. Nothing is resent while the
  connection owns a transaction or copy job, and maintenance and database-change operations
  are never resent.

## Operations

The full list is the `Operation` enumeration. The ones a data client needs:

| Operation | Output |
| --- | --- |
| `{"Sql": {"query": "…", "params": [value, …]}}` | `{"Rows": {"columns": […], "rows": [[value, …], …], "affected": n}}` |
| `{"Get": {"table", "key"}}` | `{"Record": {"row": row or null, "version": token}}` |
| `{"Insert" \| "Put": {"table", "row"}}`, `{"Delete": {"table", "key"}}` | `"Ok"` |
| `{"Range": {"table", "start", "end", "limit"}}` (limit 1 to 1000) | `{"Records": [row, …]}` |
| `{"PatchJson": {"table", "key", "field", "path", "replacement"}}` | `"Ok"` |
| `{"Traverse": {"table", "start", "hops", "inbound"}}` | `{"Records": [row, …]}` |
| `{"Search": {"table", "index", "query", "limit"}}` | `{"Search": [{"key", "row", "score"}, …]}` |
| `{"AtomicBatch": {"operations": […]}}` (1 to 1000 data operations) | `"Ok"`, or a receipt |
| `"Capabilities"` | principal, tenant, administrator flag, limits, feature names |
| `"Catalog"` | readable collections and columns (types as display strings) |
| `"AdminCatalog"` (administrator) | the full catalog: tables, types, indexes, epochs |
| `{"NamespaceCreate"}`, `{"CreateTable"}`, `{"CreateIndex"}`, `{"CreateJsonIndex"}`, `{"CreateSearchIndex"}`, `{"DropIndex"}`, `{"PreviewMigration"}`, `{"ApplyMigration"}` (administrator) | `"Ok"` or a migration preview |

SQL takes exactly one statement and positional parameters `$1`, `$2`, … (or `?`).
The supported SQL is in [operator-matrix.md](operator-matrix.md).

## Errors

`"Denied"`, `"NotFound"`, `"Constraint"`, `"Conflict"`, `"SnapshotExpired"`,
`"MixedDurability"`, `"VolatilePersistence"`, `"TransactionFailed"`,
`"StorageUnavailable"`, `"Corruption"`, `"CommitUnknown"`, `"UploadUnknown"`,
`"RequestMismatch"`, `"ReceiptExpired"`, `"Cancelled"`, and with a message
`{"Validation": "…"}`, `{"ResourceLimit": "…"}`, `{"Unsupported": "…"}`. `{"Busy":
{"retry_after_ms": n}}` is described above.

After `"TransactionFailed"`, roll the transaction back before continuing. After a
transport error or a framing error, the connection is unusable; reconnect.

## What a client implementation needs

1. TLS with a client certificate and a pinned server CA.
2. The length-prefixed JSON framing with a lossless number parser.
3. The value encoding above.
4. `Begin`, `Commit`, `Rollback`, `Sql`, and `Outcome` for reconciliation.

No test vectors are published yet. `clients/typescript` was written against this
description and runs against a started server; doing so caught this document
stating version 2 after the code had moved to 3. It uses `Begin`, `Commit`,
`Rollback`, `Sql`, `Outcome`, `Traverse`, `Search` and `PatchJson` only, so the
other operations here are still unchecked by a second implementation.
