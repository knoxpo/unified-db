# 3M rows in a 1 GiB container (2026-11-26)

First run under a real memory limit: Docker on macOS (Linux arm64 VM, 4 CPUs), one
container with `--memory=1g --memory-swap=1g --cpus=4`, so `memory.max` was 1 GiB and
swap 0. The data lived on a Docker volume. The probe was the static Linux build of
`crates/db-sim/examples/cold_memory.rs` (`aarch64-unknown-linux-musl`, release, built in
the Dockerfile's pinned Rust image), at `90b12d6` plus the probe's `/proc` reading.
Default limits: the engine read the 1 GiB cgroup limit itself, giving a 409.6 MiB memory
budget (about 205 MiB block cache, 16 MiB partition cache, 32 MiB layers, 188 MiB
admission). Not a Raspberry Pi: CPU, disk and the page cache all differ.

Steps, run by `run-1g.sh` (below): load 3,000,000 rows (1,000 per commit, checkpoints
on) into a fresh directory, then open it in a fresh process and read; with the unique,
ordered-indexed `code` column (indexed), then without (plain).

## Results

| | Indexed | Plain |
|---|---|---|
| Load time | 151 s | 112 s |
| Peak resident set, load (`VmHWM`) | 171 MB | 153 MB |
| Resident set at 1M / 2M / 3M rows | 107 / 66 / 77 MB | 102 / 70 / 81 MB |
| Commits over 100 ms / slowest | 32 / 10.6 s | 21 / 11.0 s |
| Run and snapshot bytes written | 14.4 GiB | 9.1 GiB |
| On disk after load | 3.0 GB | 2.1 GB |
| Reopen | 0.01 s | 0.01 s |
| Random point get, first pass | 85.7 µs | 273 µs |
| Random point get, repeat | 8.0 µs | 14.9 µs |
| Hot set (1,000 keys, ten times) | 4.0 µs | 12.5 µs |
| Random unique index lookup | 196.5 µs | – |
| Peak resident set, reads (`VmHWM`) | 230 MB | 206 MB |
| OOM kills | 0 | 0 |

- Both loads finished and every read found its row; nothing was killed.
- The process stayed well inside the 409.6 MiB budget. Reads grow by the block cache,
  which now holds 10,000 random blocks (about 200 MB), so the repeat pass reads from it
  (8 µs, against about 30 µs with the 64 MiB cache on macOS).
- The cgroup's `memory.peak` reached the full 1 GiB. That counts the page cache, which
  the kernel fills and then reclaims under the limit; it is not the process's memory.
  The first pass reads files the page cache no longer held, so it pays real reads from
  the volume; the plain run's 273 µs is that, not measured further.
- Slow commits are commits that waited for a background checkpoint once the next layer
  had filled (the 32 MiB pace rule).

## Limits

- One run each, on a VM on a laptop; not a Pi, an SD card or a USB SSD.
- 3M rows (3 GB) only; 10M and 100M rows not yet run under the limit.
- Single client thread; no search-indexed table.

## Reproduce

Build in the pinned image (repository root mounted at `/src`):

```text
docker run --rm -v "$PWD":/src -w /src -e CARGO_TARGET_DIR=/src/target/linux \
  -e RUSTFLAGS="-C target-feature=+crt-static --cfg chacha20_force_neon" \
  rust:1.93.1-alpine3.23 sh -c 'apk add build-base && cargo build --release --locked \
  --target aarch64-unknown-linux-musl -p db-sim --example cold_memory'
docker run --rm --memory=1g --memory-swap=1g --cpus=4 -v udb-1g-data:/data \
  -v "$PWD/target/linux/aarch64-unknown-linux-musl/release/examples":/probe:ro \
  -v "$PWD/specs/evidence/one-gib-container-2026-11-26":/scripts:ro \
  debian:bookworm-slim /scripts/run-1g.sh
```
