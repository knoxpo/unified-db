# Decoded-block cache (2026-11-26)

Every point lookup in a run decrypted and decoded its 16 KiB block, however often the
same block was read.

## Change

Decoded blocks a point lookup reads stay in one cache shared by every open run, least
recently used dropped beyond 64 MiB (`BLOCK_CACHE_BYTES`). Range reads (scans and
checkpoint merges) use cached blocks but never add to the cache, so a pass over a whole
run does not push out what lookups keep using. A lookup inside a block is now a binary
search. Partitions and blocks share one cache structure, keyed like the partition cache
by the open run's instance and never by file id, and a closed run's entries leave both.
Eviction takes the oldest from an ordered map, so it no longer scans every entry.

## Results

Same probe as [partitioned runs](../partitioned-runs-2026-11-25/README.md), 3,000,000
indexed rows, release build, macOS on Apple silicon. Base (`1f91e3c`) and new builds
read the same database, alternating, two rounds each. The machine was under other load
(load average 8–11), so times are rough. Base's first round read from a cold page cache;
the other rows had the files in the page cache.

| | Base, round 1 | New, round 1 | Base, round 2 | New, round 2 |
|---|---|---|---|---|
| Random point get, first pass | 82.8 µs | 31.6 µs | 30.4 µs | 33.1 µs |
| Random point get, repeat | 30.1 µs | 28.8 µs | 28.9 µs | 45.8 µs |
| Hot set (1,000 keys, ten times) | 27.4 µs | 6.0 µs | 25.9 µs | 9.8 µs |
| Random unique index lookup | 144.8 µs | 78.4 µs | 66.8 µs | 83.0 µs |
| Peak resident set, reads | 40 MB | 116 MB | 41 MB | 116 MB |

A hot set that fits the cache reads about three to four times faster. Random reads over
the whole 3 GB data set are not faster: 10,000 random blocks are about 200 MB, beyond
the cache, so most lookups miss, and the remaining gap is noise on a loaded machine. The
cache fills to its budget, so reads hold about 75 MB more. The load's peak was unchanged
(158 MB at the end of the load).

## Limits

- The 64 MiB budget is a constant, not yet part of one memory budget knob; the plan
  gives the block cache about 200 MiB on a 1 GB device.
- The charge counts entry bytes and struct sizes, not allocator overhead.
- One mutex guards each cache; not measured under many reading threads.
- Not measured on a Pi or under a 1 GB cgroup.

## Tests

- `point_lookups_keep_blocks_and_scans_only_read_them`: a full pass caches no block;
  lookups (present, tombstoned and absent keys) cache theirs and return the same
  entries when served from the cache; a closed run's blocks leave.
- `a_copy_with_the_same_file_id_never_reads_another_runs_cached_parts`: a copy with a
  changed byte in a block the original holds cached fails to read it.
- `the_partition_cache_drops_the_least_recently_used_beyond_its_budget`: the use order
  stays in step with the entries, also after a run is forgotten.
- Mutations caught: keying blocks by offset alone, letting scans fill the cache, and
  not dropping a closed run's blocks.
