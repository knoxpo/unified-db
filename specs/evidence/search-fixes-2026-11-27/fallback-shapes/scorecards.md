# Staged scorecards

Rows=[1000]; clients=[8]; repeats=1; seconds/cell=1; smoke=true. Ranges are per-run minima–maxima, never averaged percentiles. See findings for semantic and failure exclusions.

| Profile / engine / operation | Runs | Status | Successful ops/s | p50 ms | p95 ms | p99 ms | Max ms | Non-success attempts |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| service/unified/and | 1 | smoke | 19379.39–19379.39 | 0.37–0.37 | 0.65–0.65 | 1.07–1.07 | 3.28–3.28 | 0 |
| service/unified/common | 1 | smoke | 8907.39–8907.39 | 0.73–0.73 | 1.38–1.38 | 2.64–2.64 | 22.15–22.15 | 0 |
| service/unified/facet | 1 | smoke | 7949.42–7949.42 | 0.81–0.81 | 1.47–1.47 | 2.53–2.53 | 21.87–21.87 | 0 |
| service/unified/filter | 1 | smoke | 13170.29–13170.29 | 0.53–0.53 | 0.91–0.91 | 1.39–1.39 | 13.07–13.07 | 0 |
| service/unified/or | 1 | smoke | 11128.56–11128.56 | 0.65–0.65 | 1.13–1.13 | 1.59–1.59 | 2.81–2.81 | 0 |
| service/unified/phrase | 1 | smoke | 5739.88–5739.88 | 0.92–0.92 | 2.76–2.76 | 12.57–12.57 | 29.60–29.60 | 0 |
| service/unified/prefix | 1 | smoke | 19870.33–19870.33 | 0.37–0.37 | 0.60–0.60 | 0.93–0.93 | 2.50–2.50 | 0 |
| service/unified/rare | 1 | smoke | 23269.69–23269.69 | 0.32–0.32 | 0.48–0.48 | 0.66–0.66 | 2.53–2.53 | 0 |
| service/unified/typo | 1 | smoke | 204.48–204.48 | 25.02–25.02 | 77.83–77.83 | 83.99–83.99 | 89.48–89.48 | 0 |
