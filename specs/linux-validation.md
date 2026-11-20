# Linux validation and restore evidence

The Linux software checks and the reference hardware gate are separate. A
container or emulated run does not establish native SSD flush behavior or
physical power-loss durability.

## Executed Linux checks

The 20 November 2026 development run used Debian Bookworm, Rust/Cargo 1.93.1,
and Linux 7.0.14 in Docker Desktop's ARM64 VM on macOS. The validation container
was limited to 3 GiB RAM, no additional swap, and two CPU equivalents. Existing
application containers were left running. Build caches and evidence were bound
to the host filesystem to avoid exhausting the small VM disk.

The same pinned image and source hashes were then checked using x86_64 Linux
userland under emulation on that ARM64 VM, with the same resource limits and
one Cargo build job. The image's multi-platform digest was
`sha256:7c4ae649a84014c467d79319bbf17ce2632ae8b8be123ac2fb2ea5be46823f31`.
The daemon architecture is retained alongside the container architecture so
the emulated run cannot be mistaken for a native x86_64 deployment.

Both architectures passed all the software gates below:

- Formatting and strict workspace/all-target Clippy passed.
- Workspace tests passed: 126 passed, zero failed, one full-size test ignored.
  This includes the 1,000-cycle storage crash matrix and real mutual-TLS tests.
- The workspace release build and executable catalog example passed.
- The release restore companion verified 256 rows of 1 MiB each: exactly
  268,435,456 logical bytes. Every byte, per-record SHA-256, aggregate digest,
  and canonical row count matched. All four populated volatile rows were absent
  after restore; their catalog definition survived. The original backup archive
  remained unchanged while a distinct copied instance was opened and checked.
- The scaled run used two-row load chunks, exercising automatic checkpoints.
  It renewed verification transactions every eight rows. Recorded process peak
  RSS was 554,516,480 bytes on ARM64 and 560,074,752 bytes on emulated x86_64,
  approximately 529 and 534 MiB. These are process high-water observations for
  these synthetic runs, not extrapolated 10 GiB guarantees.

The two restores independently reproduced the same logical SHA-256:
`6ce5a7bed29d19ffbffdd28a39bade2478ad2ae7e1868ecdc8747d2c13f5c60a`.
Restore companion elapsed times were 25.30 and 25.46 seconds respectively;
these single runs do not establish benchmark repeatability or performance.

Core/storage unit-test temporary files used the Linux container filesystem.
The dedicated 256 MiB restore used a host APFS bind through Docker's filesystem
bridge. Its capacity was adequate, but it is not the native Linux SSD profile.
The raw mount, cgroup, toolchain, source hashes, stage logs, and result files are
retained in [ARM64 evidence](evidence/linux-validation-2026-11-20/arm64-container/outcome.json)
and [emulated x86_64 evidence](evidence/linux-validation-2026-11-20/amd64-emulated/outcome.json).

## Full 10 GiB reference gate

The actual reference fixture remains exactly 10,240 rows of 1,048,576 bytes.
Its data size and platform cannot be changed by small-test environment options.

The measured local preflight was blocked before loading any database payload:

- The container was ARM64; the reference target is Linux x86_64.
- Effective cgroup RAM capacity was 3 GiB, below the 60 GiB usable minimum.
- Available cgroup headroom was below 44 GiB.

Free work-filesystem capacity exceeded 60 GiB. The macOS host itself has 36 GiB
physical RAM and the existing Docker VM has 8 GiB; a larger container setting
cannot provide the missing physical capacity. No shared VM settings or running
application services were changed to bypass this constraint.

Use a nominal 64 GiB or larger Linux x86_64 machine with at least 60 GiB
OS/cgroup-visible capacity, 44 GiB available headroom, and 60 GiB free work-disk
space. Linux `MemTotal` excludes reserved memory and kernel code, so the capacity
check allows a documented 4 GiB reservation margin for a nominal 64 GiB machine.
The [kernel's proc documentation](https://www.kernel.org/doc/html/latest/filesystems/proc.html#meminfo)
defines the distinction. Available headroom is checked independently, and
visible cgroup limits cannot be bypassed by a larger host memory total.

The preflight result and cargo failure log are retained under
[reference preflight](evidence/linux-validation-2026-11-20/arm64-container/reference-preflight/full-preflight.json).
It records zero loaded bytes. This is blocked execution evidence, not a failed
10 GiB data comparison or a passed restore gate.

The [emulated x86_64 preflight](evidence/linux-validation-2026-11-20/amd64-emulated/reference-preflight/full-preflight.json)
also stopped at the memory checks with zero loaded bytes. Its architecture
check passed because the process ran x86_64 code; the recorded ARM64 daemon
context still excludes any native-hardware qualification claim.

## Reproduce on a qualifying Linux host

Install Rust 1.93.1 with Rustfmt and Clippy, OpenSSL, Bash, and normal GNU/Linux
core tools. Keep build and work disks large enough for retained evidence and
temporary checkpoints. Use an existing private work directory and a fresh
evidence destination:

```sh
FULL10GIB=1 \
UDB_10GIB_ROOT=/existing/private/local-ssd-work \
UDB_10GIB_STORAGE_LABEL="device model filesystem and deployment description" \
UDB_VALIDATION_OUTPUT_DIR=/path/to/new-linux-evidence \
  bash scripts/linux-validate.sh
```

The script checks platform/resources, preserves every command's exit status,
runs software gates and the small restore, then requests the full restore only
when prerequisites pass. It verifies that source files did not change during
the run. Result JSON must be fresh and report completion; zero selected tests
or a successful preflight cannot masquerade as a restore pass.

Use `UDB_10GIB_PREFLIGHT_ONLY=1` with the exact ignored release-test command in
[benchmark and fixture documentation](benchmarks.md) to check hardware without
loading data. A full run retains source, backup archive, restored data, and
compact evidence. Do not point cleanup commands at pre-existing application
data. Original container paths remain in archived JSON as execution metadata;
the portable compact files are stored alongside the reports.

Regular Linux CI invokes the same script. The separate manual full-validation
workflow targets an owner-managed runner labeled `self-hosted`, `linux`, `x64`,
and `unified-db-64g-ssd`. The workflow does not provision or attest hardware.

## Prepared host handoff

The refreshed handoff includes the JSON/schema fixes, exact numeric ordering,
protocol AtomicBatch SDK/replay fixes, and the additional local fixtures. Its source
manifest identifies the current checkout. The earlier archive and Linux runs
remain historical evidence for their recorded hashes; Linux software checks
for the updated source must run again on the destination host.

The local `target/linux-handoff/unified-db-linux-validation-protocol.tar.gz` bundle
contains the source, locked Cargo registry dependencies, an offline Cargo
configuration, per-file checksums, and `RUN-LINUX.md`. Its companion archive
checksum must be checked before extraction; then run `sha256sum -c FILES.sha256`
inside the extracted directory. Existing Rust 1.93.1, Rustfmt, Clippy, a C
compiler/linker, binutils, OpenSSL command-line tools supporting `req -addext`,
Bash, and GNU core/find/diff/grep/awk tools are required. Local TCP loopback
binding must be permitted for the mutual-TLS tests. Keep retained work and
evidence paths outside the checkout.
No private keys, compiled database binaries, Cargo credentials, or application
data are included. Registry dependencies are vendored; the toolchain and system
packages are not. This is a validation handoff, not a signed release artifact.

Handoff preparation verifies offline dependency resolution with an empty Cargo
cache and file integrity after extraction in a Linux container. The retained
[current handoff manifest](evidence/protocol-atomic-batch-2026-11-20/handoff.json) identifies
the archive and those checks. These packaging checks add no native-storage or
10 GiB execution claim. Transfer and full execution await a qualifying host.

## Fixes made during validation

- Persist newly created database directory ancestors and the canonical parents
  of relative backup destinations before successful completion.
- Encode checkpoints with a bounded counting pass and fallible exact-capacity
  allocation. A second bounded pass preserves the existing byte format without
  geometrically doubling a large plaintext vector.
- Reserve the authenticated, bounded recovery length exactly and fallibly.
- Replace the old one-transaction bulk verifier with bounded fresh leases.
- Strengthen the shared fixture with row-specific data, independent hashes,
  exact counts, populated volatile exclusion, immutable archive checks, phase
  timings, resource checks, and preserved failure evidence.

These changes reduce avoidable allocation and close directory persistence gaps.
They do not turn the currently memory-resident core into a disk buffer manager.
Native x86_64/SSD validation, the real 10 GiB run, sustained coverage-guided
fuzzing, independent runtime/security review, license review, and signing remain
release gates.
