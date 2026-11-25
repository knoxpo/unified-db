# Background run checkpoints

Development evidence only. One run per build, Apple M5 Max, 36 GiB RAM, macOS, release
build, local SSD, other work running on the machine. Not measured on a Raspberry Pi or
under a memory limit.

## Change

An automatic checkpoint used to merge and write its run and snapshot while holding the
commit lock, so every commit waited for it. Now the commit that triggers it syncs the log,
seals it and starts a new one (the manifest names both until the checkpoint is installed;
recovery replays the sealed log first), and a background thread writes the run and
snapshot from the state as of that commit. The next commit leader installs them if no
other generation was installed since; only the changes made after the checkpoint began stay
in memory. Commits wait for a checkpoint still being written once the new log has reached
the trigger size (32 MiB), so at most two memory layers exist. Admin checkpoint, backup
and key rotation wait for one in flight.

## Workload

`crates/db-sim/examples/cold_memory.rs load <dir> 3000000 1`: 3,000 commits of 1,000 rows
(~420-byte text), unindexed, default limits, then an admin checkpoint. The probe records
each commit's wall time. Baseline: `5c90d7d` with the same probe.

## Results

| | Baseline | Background |
|---|---|---|
| Load time | 118 s | 96 s |
| Commits over 100 ms | 46 | 18 |
| Slowest commit | 13.0 s | 11.5 s |
| Peak resident set | 243 MB | 349 MB |
| Runs created | 46 | 46 |

A first try that waited only at twice the trigger had 13 commits over 100 ms, but a
460 MB peak, over the 400 MiB share planned for a 1 GB device; it was not kept.

## Reading

- This load logs faster than merges finish, so it still waits: the slow commits left are
  the wait for the checkpoint in flight, and the slowest is a large merge. A workload that
  logs 32 MiB more slowly than a checkpoint takes does not wait at all; that was not
  measured here.
- Peak memory rises by about 100 MB: the memory layer the checkpoint is writing out and the
  one filling meanwhile both stay in memory.
- Bytes written are unchanged; the merge policy is the same.
- Closing the database waits for a checkpoint in flight (no cancellation).
