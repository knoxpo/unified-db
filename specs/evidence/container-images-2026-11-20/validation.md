# Container and hosted Studio validation — 2026-11-20

These are local implementation checks for an experimental database. They do not approve G1, qualify physical SSD/flush behavior, or establish production readiness. This directory has no Git metadata; immutable tested image IDs are recorded in `image-identities.txt` instead of claiming a source commit.

The live checkout received unrelated kernel and transaction-benchmark edits after the recorded image builds and workspace test run. The last live-checkout formatting check returned exit 1 for `crates/db-kernel/src/engine.rs`; its exact diff is preserved in `live-workspace-format.log`. This is not a passed current-checkout formatting gate. The snapshot gate results below and the tested image IDs remain distinct from those later edits. The transaction benchmark's focused test passed separately (`concurrent-benchmark-check.log`).

## Executed checks

| Check | Result | Evidence |
|---|---|---|
| `cargo fmt --all -- --check` | Recorded snapshot passed; latest live checkout fails on later kernel edits | `format.log`, `live-workspace-format.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | Passed | `clippy.log` |
| `cargo test --workspace --locked` | Passed | `workspace-tests.log` |
| Studio type check, formatting check, frontend build | Passed | Re-executed locally with Bun 1.4.0 |
| `bun test` | 124 passed, zero failures | `studio-tests.log` |
| Native hosted HTTP integration with two real mTLS databases | Passed | `native-hosted-tests.log` |
| ARM64 Alpine, distroless, and Studio builds and runtime checks | Passed | `arm64-container-tests.log` |
| AMD64 Alpine, distroless, and Studio builds and runtime checks | Passed under emulation | `amd64-emulated-container-tests.log` |
| Compose configuration validation | Passed | `docker compose ... config --quiet`, exit 0 |
| Final runtime file inventories | Passed | Compilers/build trees/private profile files absent; checked using `docker export`/`tar` |

The Docker engine is Linux ARM64 on Docker Desktop; its reported kernel/architecture is in `engine.txt`. AMD64 execution used emulation, not native x86 qualification. Builds used the manifest-list digests pinned in the Dockerfile. Alpine package repositories remain additional external build inputs.

## Invariants exercised

Database image tests use each image's non-root default. They verify authenticated readiness, rejection of an independent client's CA, durable rows and receipts across SIGTERM and variant changes, loss of memory-only rows on restart, refusal of an insecure database-key mode, and absence of a distroless shell/compiler tools.

Hosted HTTP tests start without a database profile and then connect to two independent Rust mTLS servers. They verify login, CSRF/Origin checks, forced temporary-password changes, private connection lists/uploads, same-profile-ID and same-tab-ID isolation, row/transaction/telemetry separation, credential replacement, password-reset revocation, logout, and persistent profiles after container restart. Containers run with read-only root filesystems, private tmpfs scratch, and the default `/var/lib/unified-db-studio` named state volume. The stale-profile regression asserts that a rejected revision does not retire a live transaction.

Rust unit tests additionally cover first-use-only bootstrap, absolute/idle expiry, polling that does not extend idle expiry, last-administrator protection, throttling, certificate/key mismatch and unsupported PEM rejection, encrypted-store tampering and owner binding, runtime credential cleanup/permissions, strict duplicate-key JSON rejection, authenticated-envelope ownership, deterministic size rejection, and fail-closed ambiguous metadata persistence.

A real browser exercised login, first-connection upload/test/save, live server telemetry, administrator user creation, forced password change, and the second user's empty private connection list. Hosted browser localStorage remained empty. Browser routing simulated the configured HTTPS origin against a local HTTP service; no public domain, certificate, or production reverse proxy was deployed or certified. Temporary browser-test services and their private credential profiles were removed.

Known limitations remain: a single Studio state owner, bounded serialized account/profile control requests, shared instance resource caps, and manual recovery with independently backed-up encryption keys. Revoking a GUI session does not prove rollback of an already submitted database write. Registry publishing and CI changes were outside this request.
