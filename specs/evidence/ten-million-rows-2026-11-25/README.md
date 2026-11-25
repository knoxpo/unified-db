# 10 million rows on tiered runs

Development evidence only. One run per build, Apple M5 Max, 36 GiB RAM, macOS, release
build, local SSD (91 % full during the runs). Not measured on a Raspberry Pi or under a
memory limit.

## Workload

`crates/db-sim/examples/cold_memory.rs`:

```
cold_memory load <dir> 10000000 1      # 10,000 commits of 1,000 rows (~420-byte text), then a checkpoint
cold_memory open <dir> 10000000        # reopen, then 10,000 random point gets, twice
```

The 10M runs below lifted `Limits::instance_bytes`: the admission estimate then counted
every row at its size plus 1 KiB, on disk or not, so default limits refused commits after
about 180,000 rows of this size. Fixed since; see "Findings".

"Written" counts files that appear under `runs/` (runs and snapshots). "Log" sums WAL file
sizes at each reset, so it includes zero-filled preallocation and overstates the log.

## Results

| | Before (`d588e7c`) | After filter fix |
|---|---|---|
| Load time | 1,437 s | 475 s |
| Peak resident set (load) | 1,115 MB | 435 MB |
| Run and snapshot bytes written | 36,949 MiB | 36,949 MiB |
| WAL file bytes (upper bound) | 7,504 MiB | 7,504 MiB |
| On disk after load (`runs/`) | 6.8 GB | 6.8 GB |
| Runs at the end | 5 | 5 |
| Reopen | 0.22 s, 118 MB | 0.22 s, 118 MB |
| Random point get, first pass | 127 µs | 122 µs |
| Random point get, repeat | 66 µs | 66 µs |

CPU time was 453 s before and 406 s after. Most of the wall-clock difference is time not on
the CPU, and other work was running on the machine during the first load, so the load-time
gain cannot all be credited to the fix. The peak resident set can.

At 1,000,000 rows (before the fix): 45 s, 250 MB peak, 700 MB on disk, 68 µs per get.

- **Write amplification:** about 5.4 times the final on-disk size in run and snapshot
  writes, plus the log. Rows are about 680 bytes on disk each (JSON-encoded rows with their
  metadata) against about 420 bytes of payload.
- **Reopen** reads no rows. Its 118 MB is the block indexes and filters of 6.8 GB of runs.
- **Point gets** decrypt and decode a 16 KiB block each time. There is no block cache, so the
  repeat pass is faster only because of the OS page cache.

## Findings

1. **Fixed here.** Writing a run kept every key in memory to build its Bloom filter at the
   end, about 64+ bytes per key: roughly 1 GB for a 10M-entry merge, the source of the
   1.1 GB peaks. The filter is now sized up front from an upper bound on the entries (the
   sum of the merge inputs) and filled as keys stream past. Its bit count is stored in the
   run index. Runs written before this have no such field and keep reading with the old
   rule; the 10M database from the first run opened and read correctly with the new
   binary.
2. **Fixed after these runs.** The admission budget (`instance_bytes`) counted on-disk rows,
   so default limits capped a database at about 180k rows of this size. It now counts only
   memory: the in-memory change layer (memory-only rows included), and the index entries
   and search postings kept in memory for every record. Text statistics, receipts and the
   recent-writes window are not counted. With default limits the probe then loaded
   1,000,000 rows (unindexed) in 34 s, 193 MB peak, and reopened in 0.16 s at 21 MB; 84 µs
   per point get. Not re-run at 10M with default limits. An indexed table still pays about
   160 bytes of admission per row, so default limits cap indexed tables near 1.5M rows until
   index entries move to runs. (Done since: see
   [index entries in runs](../index-entries-in-runs-2026-11-25/README.md).)
3. **Open.** Peak resident set is still 380–435 MB during a sustained load: the in-memory
   change layer (up to 32 MiB of log, about 3–4 times that in memory), the 16 MiB
   recent-writes window and its map overhead, and merge buffers. That is at the top of the
   400 MiB share planned for a 1 GB device.
4. **Open.** The load is limited by merge rewrites (about 37 GB written for 6.8 GB kept)
   and by checkpoints running under the commit lock (since moved to the background; see
   `../background-checkpoints-2026-11-25`).
