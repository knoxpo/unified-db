# Transactional S3-compatible files

This experimental module stores files inline or in a configured S3-compatible
bucket. It does not provide a distributed transaction with the bucket.

## Configure and use

The server bundles the Rust S3 adapter. Before starting the server, supply a host
credential alias using `UNIFIED_DB_S3_FILES_ACCESS_KEY_ID` and
`UNIFIED_DB_S3_FILES_SECRET_ACCESS_KEY`. For temporary credentials, also supply
`UNIFIED_DB_S3_FILES_SESSION_TOKEN`. The alias is `FILES`. Credentials load at
startup; rotate them by restarting the server. Never put credentials in SQL,
connection endpoints, database records, or browser forms.

In Studio, open **Storage → Connections**. Save a connection with an endpoint,
bucket, region, prefix, addressing style, credential alias, and enabled state.
Endpoints require HTTPS; HTTP on `127.0.0.1` is allowed for local development.
Use **Test connection** to check bucket access. Connections belong to the selected
database and authenticated tenant. Storage locations are immutable; changing
endpoint, bucket, region, prefix, or addressing style requires a new connection.
Credential alias and enabled state may change without moving existing files.

Create a field with the ObjectStorage type, or use SQL:

```sql
CREATE TABLE documents (id INTEGER PRIMARY KEY, attachment OBJECT_STORAGE);
INSERT INTO documents VALUES (1, $1);
```

The parameter is a normal tagged `Bytes` value. Each file is limited to 2 MiB.
Encoded requests, transaction bytes, and response buffers have independent
limits. Large batches may therefore fail below the sum of individual file caps.
The transport limit is 16 MiB; files are not streamed or spooled to disk.

New fields start unbound and store `File::Inline` bytes. Select a field connection
in the storage settings to upload subsequent file values. Existing inline and
remote values stay unchanged. Disabled or missing selected connections reject
new file uploads; they never silently fall back. Disabling uploads does not
revoke access to previously stored files. Explicitly unbind the field to store
new values inline. Memory-only fields must remain unbound.

The Rust terminal Dashboard supports **b** to list connections and **s** to edit
a typed storage management operation. `SaveStorageConnection`,
`ValidateStorageConnection`, `RemoveStorageConnection`, and
`BindStorageConnection` also work through the Rust SDK's `Client::execute`.
`Client::storage_connections` and `Client::file_access` provide typed results.
Core embedders install an `ObjectStorage` implementation before distributing
database clones.

## Commit and access guarantees

All adapters use the core mutation pipeline. Transactions reserve immutable
object references and hold pending payloads only in memory. Triggers,
constraints, authorization, provenance, and savepoints still apply. Only files
referenced by the final transaction are uploaded. Network uploads run outside
the database commit mutex; conflict and permission checks run again afterward.
Successful uploads precede the normal stable database commit. Explicit
transactions and atomic batches are never split into per-record transactions.

A failed upload publishes no new row. A later upload failure, transaction
conflict, rollback, cancellation, or process crash may leave private objects.
The adapter disables automatic S3 retries and uses conditional, unique-key PUTs.
An ambiguous PUT or DELETE returns `UploadUnknown` and stops writes. Inspect the
owned object prefix and reconcile the external outcome before reopening the
database. The failed upload transaction has no published database row; an orphan
does not imply a committed row. For `CommitUnknown`, reopen and reconcile the
database request receipt before deciding whether to retry.

Rows persist stable connection/key/hash/length/content-type metadata, never signed
URLs. The initial content type is `application/octet-stream`. File fields cannot
be primary keys, unique keys, ordered index keys, nested types, or ordered file
values. Clients cannot attach arbitrary remote object references. Unchanged
references remain valid during unrelated record edits.

`FileAccess` checks current row and field permissions. Inline files return bytes;
remote files return a signed GET URL valid for five minutes. The URL is bearer
access until expiry, including if database access is revoked afterward. Bucket
policies should keep objects private and prevent external overwrites or deletion
of database-managed keys. External modification is outside the commit guarantee.
Explicit authorized copy is the only core path from memory-only files to durable
files; ordinary writes cannot export volatile data.

## Retention, compatibility, and evidence

Replacing or deleting a record does not delete its object. Cleanup previews list
unreferenced objects only within the database/tenant prefix and protect active
snapshots. Cleanup revalidates the preview and requires explicit confirmation
that retained backups and restored copies no longer need the objects. Deletion
is irreversible and may complete partially. After interruption, obtain a fresh
preview. Listings over 1000 objects fail explicitly instead of returning a
truncated cleanup preview.

Database backups contain references, not remote file bytes. Back up bucket
objects separately and retain their connection configuration and host credentials.
Do not clean up a bucket prefix still needed by a restored database copy.

Native protocol version is 2. Rebuild SDK, server, and Studio bridge together;
older wire versions are rejected. Databases using the new file metadata write
snapshot/WAL format version 4; existing versions remain readable. Older binaries
must reject the new format. Databases without file metadata retain version 3.

Invariant tests cover core rollback, savepoints, partial upload failure, replay,
reopen, trigger writes, post-upload permission/configuration changes, synced
commit outcome loss, tenant/provenance checks, limits, and cleanup snapshot
protection. A controlled HTTP S3 endpoint verifies SDK request signing,
conditional PUTs, listing/deletion, URL expiry, and lost-response behavior.
These tests do not certify AWS, MinIO, or other providers end to end. Native
Azure/Firebase adapters, streaming, automatic migration/deletion, and a public
plugin SDK remain deferred.
