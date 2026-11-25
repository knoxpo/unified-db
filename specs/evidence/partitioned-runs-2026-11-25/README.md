# Partitioned run index and filter (2026-11-25)

Each open run kept its whole block index (one first key per 16 KiB block) and bloom filter
in memory, so run memory grew with the data. Measured at 3,000,000 indexed rows: two
runs held 186,253 index entries (about 12 MB of keys, about 26 MB with their structs) and
18.7 MB of filter, about 45 MB. A merge holds old and new runs at once, so up to twice
that. At 100M rows that would be about 1.5 GB.

## Change

New run format `UDBSST03`. After every 64 blocks (about 1 MiB of entries) the writer
emits a partition: those blocks' index and a filter sized exactly to the keys and groups
they hold (a group spanning partitions is filed in each). A top-level index names the
partitions. An open run keeps only that top-level index, one key per partition.
Partitions are read on demand into one cache for every run, least recently used
dropped beyond 16 MiB. Writing holds one block and one partition's index and key hashes,
whatever the run's size, so a run's filter no longer needs an upper bound on its keys
in advance.

Runs written before (`UDBSST02`) still open and keep their whole index and filter in
memory until a merge rewrites them. Earlier binaries refuse `UDBSST03` runs (file magic).

## Results

Same probe as [index entries in runs](../index-entries-in-runs-2026-11-25/README.md),
3,000,000 rows, 1,000 per commit, default limits, release build, macOS on Apple
silicon. The machine was under other load (load average 7–8), so times are rough.

| | Indexed, before | Indexed, after | Unindexed, before | Unindexed, after |
|---|---|---|---|---|
| Peak resident set, load | 429 MB | 173 MB | 246 MB | 154 MB |
| Resident set at 1M / 2M / 3M rows | 219 / 351 / 400 MB | 163 / 156 / 161 MB | 155 / 185 / 228 MB | 141 / 146 / 149 MB |
| Load time | 180 s | 167 s | 116 s | 124 s |
| Commits over 100 ms | 115 | 50 | 39 | 40 |
| Reopen (peak resident set) | 0.17 s, 84 MB | 0.04 s, 40 MB | 0.09 s, 43 MB | 0.04 s, 29 MB |
| Random point get, first pass | 102 µs | 165 µs | 72 µs | 109 µs |
| Random point get, repeat | 67 µs | 76 µs | 65 µs | 74 µs |
| Random unique index lookup | 201 µs | 271 µs | – | – |

Resident memory no longer grows with row count. The drop is larger than the 45 MB
measured above. Merges held old and new runs' indexes and filters at once, and freed
large allocations may not have been returned to the system; not broken down further.

Cost: a lookup whose partition is not cached first reads and decrypts it (about 30 KiB),
so the first pass of random reads is slower. Repeat reads are about the same. With 16 MiB
of cache, about 550 partitions (about 550 MiB of entries) stay cached; beyond that
random reads pay the partition read each time.

## Limits

- Not measured on a Pi, under a 1 GB cgroup, or at 10M or 100M rows.
- The top-level index still grows with the data, at about 100 bytes per MiB of entries
  (about 10 MB at 100 GB).
- No block cache: every block read decrypts its block. Since added: [decoded-block cache](../block-cache-2026-11-26/README.md).
- The cache budget is a constant, not part of a memory knob yet.

## Tests

- `partitions_keep_lookups_exact_while_memory_stays_bounded`: about a dozen partitions,
  groups crossing partition boundaries; every group found, point gets and ranges
  (whole, mid-run) exact; an open run holds under 2 KiB.
- `a_group_that_starts_a_partition_is_found`: a group whose only key starts a partition.
- `the_partition_cache_drops_the_least_recently_used_beyond_its_budget`.
- `a_run_written_before_partitions_still_reads`: a `UDBSST02` file written by the
  previous binary's writer (fixture in `crates/db-core/tests/fixtures/`).
- The existing run tests: tampering, wrong key, removed file, ordering, frames.

Mutations, each caught: only the first candidate partition checked for a group, a group
not filed again in a later partition, no cache eviction, a range stopping at a partition
boundary, an old run read as new.
