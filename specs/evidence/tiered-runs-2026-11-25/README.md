# Tiered run checkpoints: checkpoint write cost

Development evidence only. One run per build, Apple M5 Max, macOS, release build, local SSD.
Not measured on a Raspberry Pi or under a memory limit.

## Workload

`crates/db-sim/examples/cold_memory.rs`:

```
cold_memory load <dir> 200000 1     # 200,000 rows of about 420 bytes, then a checkpoint
cold_memory churn <dir> 30 1000     # 30 rounds: update 1,000 random rows, commit, checkpoint
```

"Written" is the size of files that appear under `runs/` during the checkpoint (new runs
and the new snapshot, which carries the derived entries).

## Results

| Build | Written over 30 checkpoints | Per checkpoint | Time in checkpoints | `runs/` on disk after |
|---|---|---|---|---|
| `16008a1` (one run, full rewrite) | 4,157 MiB | about 139 MiB, every round | 40.77 s | 154 MiB |
| `7335581` (tiered runs) | 91 MiB | 0.8–23 MiB, 3.0 MiB mean | 2.40 s | 165 MiB |

About 45 times fewer bytes and 17 times less checkpoint time for this workload. Tiered
checkpoints write mostly 0.8 MiB runs; every few rounds a merge folds the small runs into a
larger one (largest seen: 23 MiB at round 26). Run count stayed between 2 and 5. Space on
disk is about 7 % higher because updated rows exist in more than one run until a merge
reaches the oldest run.

Resident set at the end of the load was 432 MiB on the old build and 164 MiB on the new one.
The cause was not isolated; likely candidates are the 32 MiB log trigger checkpointing more
often during the load and checkpoints no longer streaming every row through memory.

## Limits

- Merges into the oldest run still rewrite it whole; with 1,000-row changes over 200,000
  rows that did not happen in 30 rounds, and it will recur at geometric intervals.
- The snapshot rewrites derived entries whole at each checkpoint (part of every round's
  0.8 MiB here); it grows with the indexes, not the changes.
- Checkpoints ran under the commit lock (since moved to the background; see
  `../background-checkpoints-2026-11-25`).
