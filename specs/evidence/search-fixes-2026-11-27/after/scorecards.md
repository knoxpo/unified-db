# Staged scorecards

Rows=[100000]; clients=[8]; repeats=3; seconds/cell=60; smoke=false. Ranges are per-run minima–maxima, never averaged percentiles. See findings for semantic and failure exclusions.

| Profile / engine / operation | Runs | Status | Successful ops/s | p50 ms | p95 ms | p99 ms | Max ms | Non-success attempts |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| constrained/unified/facet | 3 | measured | 14.83–15.28 | 484.17–495.16 | 893.88–903.97 | 989.09–1019.89 | 1052.43–1121.81 | 0 |
| constrained/unified/phrase | 3 | measured | 19.89–20.16 | 176.60–187.59 | 1492.06–1581.14 | 2666.64–2728.21 | 4135.09–4571.68 | 0 |
| service/unified/facet | 3 | measured | 660.46–729.48 | 6.05–6.75 | 50.01–51.94 | 56.00–60.53 | 75.85–95.66 | 0 |
| service/unified/phrase | 3 | measured | 801.87–853.48 | 3.25–3.47 | 52.41–54.27 | 76.32–79.12 | 150.80–208.09 | 0 |
