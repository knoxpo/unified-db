# Staged scorecards

Rows=[100000]; clients=[8]; repeats=1; seconds/cell=3; smoke=true. Ranges are per-run minima–maxima, never averaged percentiles. See findings for semantic and failure exclusions.

| Profile / engine / operation | Runs | Status | Successful ops/s | p50 ms | p95 ms | p99 ms | Max ms | Non-success attempts |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| constrained/unified/facet | 1 | smoke | 9.42–9.42 | 806.34–806.34 | 997.80–997.80 | 1000.50–1000.50 | 1000.50–1000.50 | 0 |
| constrained/unified/phrase | 1 | smoke | 24.19–24.19 | 69.00–69.00 | 2008.17–2008.17 | 2107.98–2107.98 | 2107.98–2107.98 | 0 |
