# Local container images

These images package the experimental database; they do not establish production readiness or certify storage hardware. No image is published automatically.

## Build

Run from the workspace root (Docker Buildx required):

```sh
docker buildx build --platform linux/arm64 --target alpine --load -t unified-db:alpine .
docker buildx build --platform linux/arm64 --target distroless --load -t unified-db:distroless .
docker buildx build --platform linux/arm64 --target studio --load -t unified-db-studio:local .
```

For x86, replace `linux/arm64` with `linux/amd64`. Validate each architecture separately. Use different tags if retaining both platforms locally. An unqualified build selects distroless. Builder and runtime manifest-list digests are pinned in `Dockerfile`; updating them requires rebuilding and validating both platforms. Alpine package repositories remain external build inputs.

Both database images contain `/usr/local/bin/db-server` and `/usr/local/bin/db-admin`, statically linked against musl. They default to UID/GID `65532:65532` and accept one server configuration path. The Alpine variant provides a shell; distroless does not.

## Run the database

Use the [existing server configuration](../crates/db-server/README.md), setting `listen` to `0.0.0.0:6432`, `data_dir` to `/var/lib/unified-db/data`, and `backup_root` to `/var/lib/unified-db/backups`. Keep the raw 32-byte encryption key outside the data directory. Mount configuration and TLS material separately. Bind-mounted files/directories must be accessible to UID 65532; the encryption key must be a regular file with mode 0600, not a symlink. Never put credentials in an image.

```sh
docker run -d --name unified-db \
  --publish 127.0.0.1:6432:6432 \
  --mount type=bind,src=/absolute/private/config,dst=/etc/unified-db,readonly \
  --mount type=volume,src=unified-db-data,dst=/var/lib/unified-db \
  unified-db:distroless
```

For an authenticated status check, mount a client JSON and its own client credentials, then run `docker exec unified-db /usr/local/bin/db-admin status /etc/unified-db/client.json`. Within that client configuration, use the container's listener address and paths. No anonymous health endpoint or privileged health credential is embedded. `docker stop --time 30 unified-db` sends SIGTERM directly to the Rust server. Retain data, backups, and recovery copies of encryption keys independently.

## Host Studio behind your HTTPS proxy

Studio is a separate service. It never initializes or starts a database. Users sign in, open connection settings, choose **New**, enter a native database host/port and TLS server name, upload CA/client certificates and a matching private key, test the connection, then save/select it. Addresses are resolved from the Studio container: `localhost` refers to that container. Use a reachable DNS name, a shared Docker-network service name, or `host.docker.internal` on Docker Desktop. The database must allow network access and map the uploaded client certificate to an authorized principal.

1. Create an absolute private secrets directory. Generate a separate raw 32-byte Studio encryption key with the existing CLI (do not reuse a database key):

   ```sh
   mkdir -m 700 /absolute/private/studio-secrets
   docker run --rm --user "$(id -u):$(id -g)" \
     --mount type=bind,src=/absolute/private/studio-secrets,dst=/secrets \
     --entrypoint /usr/local/bin/db-admin unified-db:alpine keygen /secrets/key
   ```

2. Write a bootstrap password of 12–256 UTF-8 bytes into `/absolute/private/studio-secrets/password`, without placing it in Compose or an image. Set both files to mode 0600 and make them readable by UID 65532. On a Linux host, use `sudo chown 65532:65532 /absolute/private/studio-secrets/key /absolute/private/studio-secrets/password`. Keep the parent directory owned by your operator account with mode 0700. Bind mounts are used because some Compose secret implementations give files mode 0444; the key loader rejects that mode.

3. Configure and start:

   ```sh
   export STUDIO_PUBLIC_URL=https://db-admin.example.com
   export STUDIO_SECRETS_DIR=/absolute/private/studio-secrets
   export STUDIO_BOOTSTRAP_USERNAME=admin
   docker compose -f docker/compose.studio.yml up -d --build
   ```

4. Route the domain root through your existing HTTPS proxy to `http://127.0.0.1:5555`. Preserve the external Host header, Origin, cookies, and `X-Studio-*` headers; permit request bodies up to 1 MiB and allow at least 120 seconds for bounded requests. For Nginx, the routing fragment is:

   ```nginx
   location / {
       proxy_pass http://127.0.0.1:5555;
       proxy_set_header Host $http_host;
       proxy_read_timeout 130s;
       client_max_body_size 1m;
   }
   ```

The proxy supplies its normal TLS configuration. A proxy running in Docker should reach Studio over a private shared network instead of container loopback. Keep the backend port private. `STUDIO_PUBLIC_URL` must be one HTTPS origin, with no path prefix, credentials, query, or fragment. Forwarded headers do not change the allowed origin. Do not cache Studio responses or log request bodies/cookies.

Sign in at that URL using the bootstrap account. **Users** lets administrators create accounts, reset temporary passwords, and disable/re-enable accounts. New/reset users must change their password before using connections. There is no public signup, email recovery, SSO, or shared connection library. Studio administrator status does not grant database privileges. Password resets and disable revoke affected sessions; the last administrator cannot be disabled.

Each user owns at most 32 connections. Certificate/key PEM files are bounded to 64 KiB each. Password hashes use Argon2id. Uploaded credentials and connection metadata are encrypted with the mounted Studio key; decrypted files exist only under private runtime scratch directories on tmpfs. The persistent `studio-state` volume contains account metadata and encrypted connection stores, never database data. Back up this volume together with an independent recovery copy of the Studio key. Losing it loses access to saved credentials; replacing it does not recover them.

Existing accounts are never reset by bootstrap variables. Sessions are memory-only and end on restart, after 30 minutes without API activity, or after eight hours. Session status polling alone does not extend idle expiry. There are at most 32 logins, 32 shared native tab/monitor connections, and 16 cached monitoring contexts per instance. Authentication and profile control requests are serialized by Rust with a bounded web queue. This is a single-instance service; a second process refuses the same state volume.

Hosted drafts/history are memory-only. Signing out clears the workbench and captured actions. Local `unified-db studio` keeps its existing bearer-link and browser-storage behavior. Revoking a session or terminating Studio does not prove that an already submitted database mutation rolled back: retain request IDs and reconcile receipts before retrying. Studio never automatically retries writes. A metadata persistence error stops further Studio metadata writes until restart and inspection.

For a non-container hosted launch, install Bun and build `db-admin`; set the same `STUDIO_*` variables plus `STUDIO_STATE_DIR` and `STUDIO_RUNTIME_DIR` to private writable directories, then run `db-admin studio --hosted`. Set `UNIFIED_DB_STUDIO_DIR` to the checkout's `studio` directory if needed. Use tmpfs for the runtime directory in deployment. Only the container runs prebuilt assets without source dependencies.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p db-admin --test hosted_http -- --ignored
UDB_CONTAINER_PLATFORM=linux/arm64 cargo test -p db-admin --test container_images -- --ignored
UDB_STUDIO_IMAGE=unified-db-studio:local cargo test -p db-admin --test hosted_http -- --ignored
cd studio
bun run check
bun run format:check
bun test
bun run build
```

The opt-in native HTTP test requires Bun, curl, and localhost sockets; its container mode requires Docker and curl. It starts two real mTLS databases, deliberately reuses profile/tab identifiers across users, checks rows/transactions/telemetry isolation, replaces credentials, resets a password, and verifies profile persistence after container restart. The database image test checks authentication, non-root defaults, SIGTERM, durable receipts/rows, memory-only restart semantics, cross-variant reopening, absent distroless shell/compiler tools, and private-key permissions.

For AMD64 tags built with the `-amd64` suffix, set `UDB_CONTAINER_PLATFORM=linux/amd64`, `UDB_ALPINE_IMAGE=unified-db:alpine-amd64`, `UDB_DISTROLESS_IMAGE=unified-db:distroless-amd64`, and `UDB_STUDIO_IMAGE=unified-db-studio:amd64` as applicable. Both container tests use isolated temporary profiles, containers and named volumes, cleaning them up on completion. Container checks are separate; an image build does not establish database recovery behavior. Keep executed architecture/runtime results in validation evidence rather than treating these commands as proof that they passed.
