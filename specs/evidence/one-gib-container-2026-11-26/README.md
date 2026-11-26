# 3M and 10M rows in a 1 GiB container (2026-11-26)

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

## 10M rows

Same container, binary and limits, `run-1g.sh 10000000` (raw output in
`output-10m.txt`). The machine was under other load (load average about 6).

| | Indexed | Plain |
|---|---|---|
| Load time | 615 s | 341 s |
| Peak resident set, load (`VmHWM`) | 172 MB | 161 MB |
| Resident set at 1M … 10M rows | 64–141 MB, no trend | 65–111 MB, no trend |
| Commits over 100 ms / slowest | 126 / 29.7 s | 44 / 21.2 s |
| Run and snapshot bytes written | 55.2 GiB | 40.0 GiB |
| On disk after load | 9.8 GB | 6.9 GB |
| Bytes written per byte kept (runs and snapshots, plus the log) | about 6.8 | about 7.1 |
| Reopen | 0.01 s | 0.01 s |
| Random point get, first pass | 254 µs | 210 µs |
| Random point get, repeat | 22.0 µs | 20.9 µs |
| Hot set (1,000 keys, ten times) | 6.1 µs | 5.1 µs |
| Random unique index lookup | 284 µs | – |
| Peak resident set, reads (`VmHWM`) | 237 MB | 211 MB |
| OOM kills | 0 | 0 |

- Memory does not grow with the data: the load's peak is 172 MB at both 3M and 10M
  rows, and reads peak at about 235 MB, the block cache filling to its share.
- Load time grows about linearly (61 s per million indexed rows, against 50 s at 3M).
- The slowest commit waited 29.7 s: a commit held behind a background checkpoint (a
  merge of large runs) once the next layer filled. Stalls of that length were the main
  cost found here; see "Merges on their own thread" below.
- First reads (about 210–250 µs) pay disk reads: 10 GB of data does not fit the page
  cache inside the limit. Repeat reads come from the block cache.
- Writes are about seven times the data kept, which matters for SD-card wear; see
  "Merges by tier" below for about 4.5 times.

## Merges on their own thread

The same 10M run after merges moved off the checkpoint (a checkpoint writes only the
changes since the last; merges of older runs run on a thread of their own and checkpoints
go on meanwhile). Raw output: [output-10m-merge-thread.txt](output-10m-merge-thread.txt).

| | Indexed before | Indexed after | Plain before | Plain after |
|---|---|---|---|---|
| Slowest commit | 29.7 s | **2.3 s** | 21.2 s | **3.1 s** |
| Commits over 100 ms | 126 | 279 | 44 | 150 |
| Load | 615 s | 625 s | 341 s | 358 s |
| Load peak RSS | 172 MB | 179 MB | 161 MB | 165 MB |
| Runs and snapshots written | 55.2 GiB | 62.8 GiB | 40.0 GiB | 44.9 GiB |
| Random get, first / repeat | 254 / 22 µs | 218 / 21 µs | 210 / 21 µs | 272 / 18 µs |
| Index lookup | 284 µs | 268 µs | – | – |
| On disk | 9.8 GB | 9.8 GB | 6.9 GB | 6.9 GB |

- The worst stall is about ten times shorter. Short stalls are more frequent: merges now
  compete with checkpoints and commits for the same disk, rather than taking turns.
- Runs and snapshots written rose about 12 %: a merge started right after each checkpoint
  takes the newest run alone, where a checkpoint used to fold its changes straight in.
- No OOM kill; peaks within 7 MB of before. Reads unchanged within run-to-run noise (one
  run each).

## Merges by tier

The same 10M run after a background merge waits for four runs of like size (each within
twice the largest before it) and merges the newest runs through that tier, rather than
merging whenever the next run is at most twice the merged size. Runs may number up to 20
(merges leave at most 15). Raw output: [output-10m-merge-tiers.txt](output-10m-merge-tiers.txt).

| | Indexed before | Indexed after | Plain before | Plain after |
|---|---|---|---|---|
| Runs and snapshots written | 62.8 GiB | **44.1 GiB** | 44.9 GiB | **32.0 GiB** |
| Written per byte kept | 6.4× | **4.5×** | 6.5× | **4.6×** |
| Runs created | 802 | 707 | 640 | 556 |
| Load peak RSS | 179 MB | 176 MB | 165 MB | 164 MB |
| On disk | 9.8 GB | 9.8 GB | 6.9 GB | 6.9 GB |
| Load (host busy, see below) | 625 s | 875 s | 358 s | 507 s |
| Slowest commit (host busy) | 2.3 s | 3.5 s | 3.1 s | 2.1 s |
| Random get, first / repeat / hot (host busy) | 218 / 21 / 5.8 µs | 322 / 36 / 10.1 µs | 272 / 18 / 5.7 µs | 795 / 74 / 14.8 µs |

- Bytes written fell about 30 % in both modes, close to the model (6.8× to 4.5× at 800
  checkpoints). They depend on the merge policy, not on the host's speed.
- Timings are not comparable: the host ran at a load average near 20 from other work
  during this run, and even the first million rows, where the policies barely differ,
  loaded at half the earlier speed. Gets of 1,000 hot keys, served from the block cache,
  also took about twice as long. More runs do cost each get more filter probes; how much
  awaits a run on a quiet host.
- No OOM kill.

## Limits

- One run each, on a VM on a laptop; not a Pi, an SD card or a USB SSD.
- 100M rows not yet run under the limit.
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
  debian:bookworm-slim /scripts/run-1g.sh [rows]
```
