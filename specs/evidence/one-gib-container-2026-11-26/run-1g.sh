#!/bin/sh
# Runs inside a container limited to 1 GiB (no swap). Data on a Docker volume at /data.
# Argument: rows to load (default 3,000,000).
set -u
ROWS=${1:-3000000}
P=/probe/cold_memory
cg=/sys/fs/cgroup
echo "memory.max $(cat $cg/memory.max) swap.max $(cat $cg/memory.swap.max 2>/dev/null)"
for mode in indexed plain; do
  rm -rf /data/db
  echo "== $mode load"
  start=$(date +%s)
  if [ $mode = indexed ]; then $P load /data/db $ROWS 1 indexed; else $P load /data/db $ROWS 1; fi
  echo "exit $? in $(( $(date +%s) - start ))s"
  echo "== $mode open"
  if [ $mode = indexed ]; then $P open /data/db $ROWS indexed; else $P open /data/db $ROWS; fi
  echo "exit $?"
  du -sh /data/db
done
echo "cgroup memory.peak $(cat $cg/memory.peak 2>/dev/null)"
grep -E "oom" $cg/memory.events
