# Index entries in runs (2026-11-25)

Index entries (unique claims, ordered and JSON-path index keys, graph adjacency) moved
from a whole in-memory map into the sorted runs the records use. Each (entry, record)
pair is one run key, `!a:<entry>\0<record>`, with an empty value or a tombstone. The
changes since the last checkpoint stay in memory over the runs, as records do. The run
filter also files each entry (the key part before the NUL), so a unique check or index
lookup reads only runs that may hold the entry.

## How measured

`crates/db-sim/examples/cold_memory.rs`, new `indexed` mode: the probe table gains a
`code` text column with a unique claim and an ordered index (`by_code`). 3,000,000 rows
of about 420 bytes, 1,000 per commit, default limits, release build, macOS on Apple
silicon, no memory cap. The same probe ran against the previous commit (9067839).

```bash
cold_memory load <dir> 3000000 1 indexed
cold_memory open <dir> 3000000 indexed
```

## Results

| | 9067839 | This change |
|---|---|---|
| Rows loaded | about 350,000, then `ResourceLimit("instance memory")` | 3,000,000 |
| Load time | refused after 11 s | 163 s |
| Peak resident set during load | 679 MB (at refusal) | 542 MB |
| Commits over 100 ms | n/a | 44 |
| Slowest commit | n/a | 22.2 s |
| Reopen | 1.81 s, 710 MB | 0.18 s, 79 MB |
| Random point get (first / repeat) | n/a (in memory) | 89 / 65 µs |
| Random unique index lookup | n/a (in memory) | 200 µs |
| Disk | 345 MB | 2.9 GB |

Before, the whole entry map was in memory and counted against the 256 MiB admission
budget, so an indexed table of this shape was refused near 350k rows. Now entries in
runs cost no admission and reopen reads no entry.

## Limits found

- **Peak memory is over the 1 GB Pi plan.** 542 MB peak during the load, against 349 MB
  for the unindexed load at the same row count and the 400 MiB planned. The memory layer
  holds two more keys per row (the pair strings and map slots), and the checkpoint trigger
  counts only log bytes, so each memory layer is larger. Not yet tuned.
- **Slow commits got worse under a sustained load:** 44 over 100 ms and a 22 s slowest,
  against 18 and 11.5 s unindexed. Runs carry about twice the keys, so merges take longer
  and a load faster than merges waits on them.
- **An index lookup costs about three point gets:** a group filter check per run, a block
  read for the entry, then the record. No block cache yet.
- **A schema change over runs** (create or drop an index) re-derives every entry in memory
  before the next checkpoint writes them out, as before; on a table larger than memory it
  needs a sorted external pass.
- **Old snapshots:** a checkpoint written before this change saved every entry in its
  snapshot; open still reads that into the memory layer. Tested only at the unit level,
  not by opening a database an earlier binary wrote. Earlier binaries refuse snapshots
  written now (the entry field is missing).
- Search postings and text statistics still stay in memory for every record.

## Tests

- `index_entries_live_in_runs_and_keep_lookups_and_constraints_exact`: after a
  checkpoint only memory-only rows' entries stay in memory; lookups, ranges, unique
  claims and a foreign key on a unique column are served from runs; removals and key
  changes over runs are hidden; no key of a memory-only table (record, hidden record or
  entry) is in any run; equal after reopen.
- `a_schema_change_over_runs_hides_entries_no_record_holds`: drop and create an index over
  runs; entries equal a derivation from scratch before and after checkpoint and reopen.
- `the_filter_files_every_group_and_rules_out_most_absent_ones` (run level).
- Admission test tightened: rows and entries in runs now cost exactly 0.

Mutations, each caught: group filter not filed (3 tests fail), stale entries not hidden
after a schema change, memory-only record keys written to a run, memory-only entries
dropped at checkpoint, removals over runs not hidden. One survived: dropping the
memory-only filter on entry keys at write, because the durable copy the checkpoint writes
from already has none; kept as a second guard.

Also fixed in passing: a memory-only row removed after a run existed left a tombstone
carrying its record key, which the next checkpoint wrote into the run.
