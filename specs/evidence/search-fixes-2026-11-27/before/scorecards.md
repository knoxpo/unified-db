# Staged scorecards

Rows=[100000]; clients=[8]; repeats=3; seconds/cell=60; smoke=false. Ranges are per-run minima–maxima, never averaged percentiles. See findings for semantic and failure exclusions.

| Profile / engine / operation | Runs | Status | Successful ops/s | p50 ms | p95 ms | p99 ms | Max ms | Non-success attempts |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| constrained/unified/search | 3 | failed | N/A | N/A | N/A | N/A | N/A | 0 |
| service/unified/facet | 3 | measured | 695.32–805.49 | 5.56–6.33 | 48.56–51.35 | 54.72–60.63 | 64.78–83.36 | 0 |
| service/unified/phrase | 3 | measured | 201.95–205.04 | 5.88–6.00 | 191.14–196.07 | 405.23–416.23 | 687.16–1074.16 | 0 |
