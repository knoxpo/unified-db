# Native server

For local development, run `cargo run --release --locked -p db-admin` from the
checkout, or install the `unified-db` binary and run `unified-db`. This creates
matching private local credentials, starts this same server core, verifies mTLS
readiness, and opens the connected terminal UI. `unified-db start`, `status`,
`sql`, `stop`, and `restart` cover headless use. See the root README for the
one-command workflow. The configuration below remains available for explicit
deployments and externally managed server processes.

This server uses the shared experimental Rust core. It has no plaintext listener and requires a client certificate signed by the configured client CA. A server-owned SHA-256 leaf-certificate mapping fixes each connection's principal, tenant, and administrative capability. Neither tenant nor effective roles are accepted from request fields.

Build with `cargo build --release --workspace`. Generate an independent 32-byte encryption key with `db-admin keygen /etc/unified-db/master.key`; the directory must already exist. Keep this file outside the data directory, with permissions `0600`.

Run `db-server /etc/unified-db/server.json` using this configuration shape. Replace the 64-zero fingerprint with the lowercase SHA-256 digest of the client's leaf certificate DER.

```json
{
  "listen": "127.0.0.1:6432",
  "data_dir": "/var/lib/unified-db/data",
  "key_file": "/etc/unified-db/master.key",
  "tls_cert": "/etc/unified-db/server.pem",
  "tls_key": "/etc/unified-db/server.key",
  "client_ca": "/etc/unified-db/client-ca.pem",
  "identities": {
    "0000000000000000000000000000000000000000000000000000000000000000": {
      "principal": "operator",
      "tenant": "catalog-team",
      "admin": true
    }
  },
  "max_connections": 64,
  "socket_timeout_ms": 30000,
  "max_inflight_bytes": 67108864,
  "backup_root": "/var/lib/unified-db/backups"
}
```

Obtain the fingerprint with `openssl x509 -in client.pem -outform DER | openssl dgst -sha256`. The mapping uses the digest only, without the command's prefix. TLS certificates and keys are PEM files. The database encryption key is a separate raw 32-byte file, not a PEM key.

The optional `limits` object overrides core admission limits. Omit it to use core defaults; consult the Rust `Limits` type for the complete supported fields. Socket read/write deadlines, a maximum connection count, a shared in-flight frame-byte pool, at most 16 explicit transactions, and at most 16 copy jobs per connection limit retained resources. Oversized result frames fail explicitly; narrow the query or request a smaller range. The frame pool bounds encoded buffers, not the complete process RSS or allocator overhead.

The listener announces readiness only after recovery and integrity checking succeed. SIGINT, SIGTERM, or the stdin line `shutdown` stops admission, cancels uncommitted work, closes idle sockets, and joins connection workers. A forced process termination relies on WAL recovery.

## Native protocol

Each frame has a four-byte big-endian JSON payload length and a versioned `Request` or `Response`. Payloads are capped at 16 MiB before buffering. Unknown versions and unsupported operations fail explicitly. SDK and server share `db_core::wire` types.

Explicit transactions belong to their connection. A second connection cannot read, write, or commit another connection's handle. `Cancel` is the exception: a separate authenticated connection with the same principal and tenant may cancel that owner's handle. Disconnect discards uncommitted transactions and copy jobs. Handles do not resume across disconnect or restart.

Autocommit operations that produce mutations return a commit receipt. Repeating the same request ID and operation returns the stored receipt; a different operation under a live ID is rejected. Read-only operations return their authorized values. Use an explicit transaction when the application needs statement results before a separate commit. Reconcile a lost response with `Outcome`; transport failure never proves rollback. Durable receipts have the core's published retention window, while volatile receipts disappear on restart.

`AtomicBatch` accepts 1–1000 ordered data operations, SQL statements, or routine calls under one statement boundary. Nested batches and transaction/admin controls are rejected. A failure aborts the whole batch. `Range` accepts 1–1000 rows, an inclusive start key, and an exclusive end key. Use an explicit transaction for a shared snapshot across multiple pulls. No durable or disconnect-resumable query cursor is advertised.

The SDK's ingestion iterator submits independent bounded atomic chunks and yields one receipt per pull. Cancelling the iterator prevents the next chunk; completed chunks stay committed. Copy jobs similarly make partial progress explicit. Privileged volatile export requires source read, destination write, and a separately granted export capability, including for administrators.

## Security and operations

Certificates are checked again against the current clock at request and core authorization boundaries, including commit. The trusted embedding API `ServerHandle::replace_identities` revokes/reassigns mappings; existing sessions cannot silently adopt a changed identity. The standalone executable loads mappings at startup, so change the file and restart it to apply mapping changes. Table/field policies can be revoked online through the core grant interface.

`Backup.destination` is a simple snapshot name under `backup_root`, never an arbitrary client-selected filesystem path. Remote rotation accepts a simple key filename under the original encryption-key directory. New key files must already exist with private permissions. After successful rotation, update `key_file` in the configuration before restarting. Keep recovery copies of keys independently from encrypted data and backups.

There is no anonymous health endpoint. `Status` and `Metrics` are authenticated administrative operations. Metrics contain aggregate request/error/denial counters, connection and transaction counts, in-flight frame bytes, and total request time without tenant or key labels. Authentication outcomes write durable metadata-only audit events; unauthenticated failures use a fixed synthetic host identity. Required authentication audit failure prevents admission. Request payloads, bind values, results, and volatile contents are not logged. Ordinary data-dependent outcomes do not enter authentication audit events. Database status and CLI integrity/restore tools provide the initial operational evidence; production SLOs and Linux fault-model validation remain separate release gates.

Run `cargo test -p db-server` for real local mTLS tests. They require OpenSSL and permission to bind ephemeral localhost sockets; all certificate material is generated in temporary directories.
